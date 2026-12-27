//! Shells in the folders of projects, and a command that opens one in a terminal
//! of the desktop.

use std::{
    ffi::{OsStr, OsString},
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    time::Instant,
};

use retrowork_platform::{DocumentId, SettingDefinition, task::ProcessSpec};
use rustix::fs::{Access, AtFlags, CWD, accessat};

use super::*;

const TITLE: &str = "Open in External Terminal";
const LIMIT: usize = 32;

pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    workspace: &Rc<ProjectWorkspace>,
    menu: MenuId,
    context: MenuContext,
) -> Result<(), ActivationError> {
    let executable = cx.setting(
        SettingDefinition::new(
            "terminal.executable",
            String::new(),
            "The program that Open in External Terminal starts. Leave empty for the first \
             one that is installed.",
        )
        .user_only(),
    )?;
    let arguments = cx.setting(
        SettingDefinition::new(
            "terminal.arguments",
            Vec::<String>::new(),
            "The arguments of that program, before the command of the shell. The argument \
             {directory} stands for the folder.",
        )
        .user_only(),
    )?;
    let command = CommandId::literal("projects.open-in-terminal");
    let workspace = workspace.clone();
    cx.register_command(
        CommandDefinition::new(command.clone(), TITLE, move |cx| {
            workspace.open_terminal(executable.get(), arguments.get(), cx)
        })
        .available_when(|_, services, args| {
            let workspace = services
                .get::<ProjectWorkspace>()
                .ok_or("Project service unavailable")?;
            workspace.selected_shell_place(args).map(drop)
        })
        .in_context_when_available(),
    )?;
    cx.menu_item(menu, "open-in-terminal", TITLE, command.clone(), None, 200)?;
    for context in [context, MenuContext::TreeNode(ViewId::literal(VIEW_FILES))] {
        cx.context_menu_item(
            context,
            "open-in-terminal",
            TITLE,
            command.clone(),
            Some(serde_json::json!({ "tree": true })),
            303,
        )?;
    }
    Ok(())
}

/// A folder for a shell, and the project whose tools it gets.
pub struct ShellPlace {
    /// The folder.
    pub folder: PathBuf,
    project: Option<(Arc<Project>, Arc<dyn ProjectProvider>, serde_json::Value)>,
}

impl ShellPlace {
    /// The program that starts `shell` in the folder, with its arguments. Without
    /// a `shell` it is the login shell of the user.
    ///
    /// The shell gets the tools of the project as far as they are known. This can
    /// run some of them, so it does not belong on the thread of the window.
    pub fn command(self, shell: Option<OsString>) -> Vec<OsString> {
        let login = || std::env::var_os("SHELL").filter(|it| Path::new(it).is_absolute());
        let shell = shell.or_else(login).unwrap_or_else(|| "/bin/sh".into());
        self.starting([shell, "-i".into()])
    }

    /// Starts `program`, which its arguments follow, in the folder with the tools
    /// of the project.
    fn starting(self, program: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
        let environment = (self.project.as_ref()).and_then(|(project, provider, facts)| {
            provider.terminal_environment(&project.root, facts).ok()
        });
        command_in(&self.folder, program, environment.unwrap_or_default())
    }
}

/// A program of a project that runs in a terminal.
pub struct TerminalProgram {
    /// What it is called.
    pub title: String,
    /// When the user asked for it.
    pub asked_at: Instant,
    /// Whether the caret is still where it was then, so that what the user types
    /// next is for the program.
    pub takes_keyboard: bool,
    pub(super) caret: Option<Caret>,
    pub(super) place: ShellPlace,
    pub(super) spec: ProcessSpec,
}

impl TerminalProgram {
    /// The folder it starts in.
    pub fn folder(&self) -> &Path {
        &self.place.folder
    }

    /// The program with its arguments, and the variables set for it.
    ///
    /// It gets the tools of the project as far as they are known. This can run
    /// some of them, so it does not belong on the thread of the window.
    pub fn command(self) -> (Vec<OsString>, BTreeMap<String, String>) {
        let ProcessSpec {
            program,
            args,
            env,
            env_remove,
            ..
        } = self.spec;
        let words = std::iter::once(program).chain(args).map(OsString::from);
        let mut command = self.place.starting(words);
        let removed = (env_remove.into_iter()).flat_map(|name| ["-u".into(), name.into()]);
        command.splice(1..1, removed);
        (command, env)
    }
}

/// Shows a program in a terminal.
pub(super) type StartProgram = Rc<dyn Fn(TerminalProgram, &mut Shell)>;

/// A place in a text: the document, its revision and the caret.
pub(super) type Caret = (DocumentId, u64, TextPoint);

/// Where the user is in the text in front.
pub(super) fn caret(shell: &Shell) -> Option<Caret> {
    let document = shell.active_document()?;
    let session = document.provider.session()?;
    Some((document.id, session.revision(), shell.cursor(document.id)?))
}

fn from_tree(args: Option<&serde_json::Value>) -> bool {
    args.and_then(|args| args.get("tree"))
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

impl Session {
    pub(super) fn shell_place(&self, folder: PathBuf) -> ShellPlace {
        let current = self.current.as_ref();
        ShellPlace {
            folder,
            project: current.and_then(|current| {
                let provider = current.provider.clone()?;
                Some((
                    current.project.clone(),
                    provider,
                    self.configured.facts.clone(),
                ))
            }),
        }
    }
}

impl ProjectWorkspace {
    /// The place for a new shell: the folder of the active project, or the home
    /// folder of the user without one.
    pub fn shell_place(&self) -> ShellPlace {
        let session = &self.state.borrow().active;
        let root = session
            .current
            .as_ref()
            .map(|current| current.project.root.clone());
        let folder = root
            .or_else(std::env::home_dir)
            .unwrap_or_else(|| "/".into());
        session.shell_place(folder)
    }

    /// The place for a shell where the user is in the project trees: the selected
    /// folder, or else the one of the project. If `args` say that the user chose
    /// this for a row of a tree, it is the folder of that row or of its file.
    pub fn selected_shell_place(
        &self,
        args: Option<&serde_json::Value>,
    ) -> Result<ShellPlace, String> {
        let state = self.state.borrow();
        if from_tree(args) {
            let folder = self.highlighted_folder();
            let row = state.highlighted_item();
            let (folder, (session, _)) = folder.zip(row).ok_or("Select a file or folder")?;
            return Ok(session.shell_place(folder));
        }
        let session = &state.active;
        let project = session.current.as_ref().ok_or("Open a project first")?;
        let selected = (session.selected.as_deref())
            .and_then(|row| row.split_once('/'))
            .and_then(|(_, local)| session.navigation.directory(local));
        let folder = selected.unwrap_or(&project.project.root).to_owned();
        Ok(session.shell_place(folder))
    }

    fn open_terminal(
        &self,
        executable: String,
        arguments: Vec<String>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        if Arc::strong_count(&self.terminal_launches) > LIMIT {
            return Err(CommandError::failed(
                "Too many external terminal launchers are still running",
            ));
        }
        let place = (self.selected_shell_place(cx.args)).map_err(CommandError::failed)?;
        let directory = place.folder.clone();
        let inbox = cx.services.inbox();
        let slot = self.terminal_launches.clone();
        std::thread::Builder::new()
            .name("external-terminal".into())
            .spawn(move || {
                let _slot = slot;
                let launch = || {
                    let mut command = launcher(
                        &executable,
                        &arguments,
                        &directory,
                        std::env::var_os("PATH").as_deref(),
                    )?;
                    command.args(place.command(None));
                    let program = command.get_program().to_string_lossy().into_owned();
                    let child = command
                        .spawn()
                        .map_err(|error| format!("Cannot start {program}: {error}"))?;
                    Ok::<_, String>((program, child))
                };
                match launch() {
                    Ok((program, mut child)) => {
                        let _ = inbox.post_blocking(Box::new(move |cx| {
                            cx.shell
                                .trace_mut()
                                .record("terminal.started", directory.display().to_string());
                            cx.shell.set_status(format!(
                                "Started terminal launcher for {}",
                                directory.display()
                            ));
                        }));
                        match child.wait() {
                            Ok(status) if status.success() => {}
                            Ok(status) => {
                                report_error(&inbox, format!("{program} exited with {status}"))
                            }
                            Err(error) => {
                                report_error(&inbox, format!("Cannot wait for {program}: {error}"))
                            }
                        }
                    }
                    Err(error) => report_error(&inbox, error),
                }
            })
            .map_err(|error| {
                CommandError::failed(format!("Cannot start terminal worker: {error}"))
            })?;
        Ok(())
    }
}

fn report_error(inbox: &retrowork_platform::services::Inbox, error: String) {
    let _ = inbox.post_blocking(Box::new(move |cx| {
        let message = format!("{TITLE}: {error}");
        cx.shell.trace_mut().record("terminal.failed", &message);
        cx.shell.output().append(&message, Tone::Error);
        cx.shell.set_status(message);
    }));
}

fn launcher(
    configured: &str,
    arguments: &[String],
    directory: &Path,
    path: Option<&OsStr>,
) -> Result<Command, String> {
    let on_path = |program: &str| {
        // A relative PATH entry is relative to the IDE, not to the project.
        std::env::split_paths(path?)
            .filter_map(|folder| std::path::absolute(folder.join(program)).ok())
            .find(|file| {
                file.is_file() && accessat(CWD, file, Access::EXEC_OK, AtFlags::EACCESS).is_ok()
            })
    };
    let mut command = if !configured.is_empty() {
        let file = Path::new(configured);
        let program = if file.components().count() > 1 || configured.contains('/') {
            std::path::absolute(file)
                .map_err(|error| format!("Cannot resolve {configured}: {error}"))?
        } else {
            on_path(configured).ok_or_else(|| {
                format!("Configured terminal executable {configured} was not found on PATH")
            })?
        };
        let mut command = Command::new(program);
        command.args(arguments.iter().map(|arg| {
            if arg == "{directory}" {
                directory.as_os_str()
            } else {
                OsStr::new(arg)
            }
        }));
        command
    } else if let Some(program) = on_path("xdg-terminal-exec") {
        let mut command = Command::new(program);
        let mut argument = OsString::from("--dir=");
        argument.push(directory);
        command.arg(argument).arg("--");
        command
    } else if let Some(program) = on_path("cosmic-term") {
        let mut command = Command::new(program);
        command
            .args(["--no-daemon", "--working-directory"])
            .arg(directory)
            .arg("--");
        command
    } else if let Some(program) = on_path("xterm") {
        let mut command = Command::new(program);
        command.arg("-e");
        command
    } else {
        return Err("No external terminal found. Set terminal.executable in user settings or install xdg-terminal-exec, cosmic-term or xterm.".into());
    };
    command
        .current_dir(directory)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

/// The command that starts `program`, which its arguments follow, in `directory`
/// with the changes of `environment`.
fn command_in(
    directory: &Path,
    program: impl IntoIterator<Item = OsString>,
    environment: BTreeMap<&'static str, Option<OsString>>,
) -> Vec<OsString> {
    // A terminal server can ignore the launcher's environment and directory.
    // Put both on the command that runs inside the terminal.
    let mut command = vec!["/usr/bin/env".into(), "-C".into(), directory.into()];
    command.extend(
        environment
            .iter()
            .filter(|(_, value)| value.is_none())
            .flat_map(|(name, _)| [OsString::from("-u"), (*name).into()]),
    );
    command.extend(environment.into_iter().filter_map(|(name, value)| {
        let value = value?;
        let mut assignment = OsString::from(name);
        assignment.push("=");
        assignment.push(value);
        Some(assignment)
    }));
    command.extend(program);
    command
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt as _};

    use super::*;

    fn executable(folder: &Path, name: &str) -> PathBuf {
        let file = folder.join(name);
        fs::write(&file, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        file
    }

    #[test]
    fn discovers_launchers_and_keeps_configured_arguments_literal() {
        let bin = tempfile::tempdir().unwrap();
        let path = Some(bin.path().as_os_str());
        let directory = Path::new("/project/space λ $;[]");
        let xterm = executable(bin.path(), "xterm");
        let cosmic = executable(bin.path(), "cosmic-term");
        let xdg = executable(bin.path(), "xdg-terminal-exec");
        let args = ["--where".into(), "{directory}".into(), "$HOME;*".into()];
        let configured = launcher("xterm", &args, directory, path).unwrap();
        assert_eq!(configured.get_program(), xterm);
        assert_eq!(configured.get_current_dir(), Some(directory));
        assert_eq!(
            configured.get_args().collect::<Vec<_>>(),
            ["--where", "/project/space λ $;[]", "$HOME;*"]
        );

        let discovered = launcher("", &args, directory, path).unwrap();
        assert_eq!(discovered.get_program(), xdg);
        assert_eq!(
            discovered.get_args().collect::<Vec<_>>(),
            ["--dir=/project/space λ $;[]", "--"]
        );
        fs::remove_file(xdg).unwrap();
        let discovered = launcher("", &[], directory, path).unwrap();
        assert_eq!(discovered.get_program(), cosmic);
        assert_eq!(
            discovered.get_args().collect::<Vec<_>>(),
            [
                "--no-daemon",
                "--working-directory",
                "/project/space λ $;[]",
                "--"
            ]
        );
        fs::remove_file(cosmic).unwrap();
        let discovered = launcher("", &[], directory, path).unwrap();
        assert_eq!(discovered.get_program(), xterm);
        assert_eq!(discovered.get_args().collect::<Vec<_>>(), ["-e"]);
        assert!(
            launcher("missing", &[], directory, path)
                .unwrap_err()
                .contains("Configured terminal executable")
        );
        fs::remove_file(xterm).unwrap();
        assert!(
            launcher("", &[], directory, path)
                .unwrap_err()
                .contains("No external terminal found")
        );
    }

    #[test]
    fn absent_path_requires_an_explicit_launcher_path() {
        const CHILD: &str = "RETROWORK_TEST_TERMINAL_WITHOUT_PATH";
        if std::env::var_os(CHILD).is_none() {
            let folder = tempfile::tempdir().unwrap();
            executable(folder.path(), "cosmic-term");
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "terminal::tests::absent_path_requires_an_explicit_launcher_path",
                ])
                .current_dir(folder.path())
                .env(CHILD, "1")
                .env_remove("PATH")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }

        let folder = std::env::current_dir().unwrap();
        let file = folder.join("cosmic-term");
        let path = std::env::var_os("PATH");
        assert!(path.is_none());
        assert_eq!(
            launcher("", &[], &folder, Some("".as_ref()))
                .unwrap()
                .get_program(),
            file
        );
        assert!(
            launcher("", &[], &folder, path.as_deref())
                .unwrap_err()
                .contains("No external terminal found")
        );
        assert!(
            launcher("cosmic-term", &[], &folder, path.as_deref())
                .unwrap_err()
                .contains("Configured terminal executable")
        );
        let command = launcher(file.to_str().unwrap(), &[], &folder, path.as_deref()).unwrap();
        assert_eq!(command.get_program(), file);
    }

    #[test]
    fn discovery_skips_a_launcher_the_effective_user_cannot_execute() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let inaccessible = executable(first.path(), "cosmic-term");
        // The effective owner cannot use the other-user bit. Root can use any
        // execute bit, so it needs a file with no execute bits.
        let mode = if rustix::process::geteuid().is_root() {
            0o600
        } else {
            0o601
        };
        fs::set_permissions(inaccessible, fs::Permissions::from_mode(mode)).unwrap();
        let usable = executable(second.path(), "cosmic-term");
        let path = std::env::join_paths([first.path(), second.path()]).unwrap();
        let command = launcher("", &[], first.path(), Some(&path)).unwrap();
        assert_eq!(command.get_program(), usable);
        let configured = launcher("cosmic-term", &[], first.path(), Some(&path)).unwrap();
        assert_eq!(configured.get_program(), usable);
    }

    #[test]
    fn shell_command_replaces_or_removes_launcher_environment() {
        let folder = tempfile::tempdir().unwrap();
        let directory = folder.path().join("space λ $;[]");
        fs::create_dir(&directory).unwrap();
        executable(&directory, "project-only-command");
        let launcher = executable(folder.path(), "launcher");
        fs::write(
            &launcher,
            r#"#!/bin/sh
export PATH=/server/bin RUSTUP_TOOLCHAIN=old-toolchain RUSTUP_TOOLCHAIN_SOURCE=old-source
exec "$@"
"#,
        )
        .unwrap();
        let shell = executable(folder.path(), "probe");
        fs::write(
            &shell,
            r#"#!/bin/sh
printf '%s\n' "$PWD" "${RUSTUP_TOOLCHAIN-unset}" "${RUSTUP_TOOLCHAIN_SOURCE-unset}" "${ACTIVE_RUN_SECRET-unset}" "$1"
/usr/bin/printenv PATH || printf 'unset\n'
command -v project-only-command || printf 'missing\n'
"#,
        )
        .unwrap();
        for (toolchain, path) in [
            (Some("project-toolchain"), Some("/toolchain/bin")),
            (None, Some("/standalone/bin")),
            (None, None),
        ] {
            let output = Command::new(&launcher)
                .args(command_in(
                    &directory,
                    [shell.as_os_str().to_owned(), "-i".into()],
                    BTreeMap::from([
                        ("PATH", path.map(Into::into)),
                        ("RUSTUP_TOOLCHAIN", toolchain.map(Into::into)),
                        ("RUSTUP_TOOLCHAIN_SOURCE", None),
                    ]),
                ))
                .env_clear()
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                format!(
                    "{}\n{}\nunset\nunset\n-i\n{}\nmissing\n",
                    directory.display(),
                    toolchain.unwrap_or("unset"),
                    path.unwrap_or("unset")
                )
            );
        }
    }
}
