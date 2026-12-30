//! Starts a terminal, and finds the program that is to run in one.

use std::{collections::BTreeMap, ffi::OsString, path::PathBuf, sync::Arc};

use crossbeam_channel::select;
use retrowork_host::{
    RawPath,
    place::Place,
    programs,
    reach::Reached,
    task::ProcessSpec,
    work::{Link, Lost, Never, Question, Work},
};
use serde::{Deserialize, Serialize};

use crate::{Path, Project, works};

/// A folder for a shell, and the project whose tools it gets.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShellPlace {
    /// The folder. Without one it is the home folder of the user.
    pub folder: Option<RawPath>,
    /// The project, and what is known about its tools.
    #[serde(with = "retrowork_host::json")]
    pub(crate) project: Option<(Arc<Project>, serde_json::Value)>,
}

impl ShellPlace {
    /// Asks how to start `shell` in the folder. Without a `shell` it is the login
    /// shell of the user.
    pub fn shell(self, shell: Option<String>) -> FindTerminalCommand {
        FindTerminalCommand {
            place: self,
            runs: Runs::Shell(shell),
        }
    }
}

/// Asks for the command that runs something in a terminal.
///
/// It gets the tools of its project as far as they are known.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FindTerminalCommand {
    pub(crate) place: ShellPlace,
    pub(crate) runs: Runs,
}

/// What runs in a terminal.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum Runs {
    /// This shell, or the login shell of the user.
    Shell(Option<String>),
    Program(Box<ProcessSpec>),
}

/// The command that runs something in a terminal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalCommand {
    /// Where it starts.
    pub folder: RawPath,
    /// The program, which its arguments follow. It goes to the folder by itself.
    pub words: Vec<OsString>,
    /// The variables that are set for it.
    pub environment: BTreeMap<String, String>,
}

impl Question for FindTerminalCommand {
    const NAME: &'static str = "find the command of a terminal";
    type Answer = Result<TerminalCommand, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let home = || std::env::home_dir().map(RawPath::from);
        let folder = self.place.folder.or_else(home);
        let folder = folder.unwrap_or_else(|| Path::new("/").into());
        let mut tools = BTreeMap::new();
        if let Some((project, facts)) = &self.place.project
            && let Ok(Some(provider)) = works::provider_of(place, project)
        {
            // A shell without the tools is better than none.
            tools = (provider.terminal_environment(&project.root, facts)).unwrap_or_default();
        }
        let (words, removed, environment) = match self.runs {
            Runs::Shell(shell) => {
                let login = || std::env::var_os("SHELL").filter(|it| Path::new(it).is_absolute());
                let shell = shell.map(OsString::from).or_else(login);
                let shell = shell.unwrap_or_else(|| "/bin/sh".into());
                (vec![shell, "-i".into()], Vec::new(), BTreeMap::new())
            }
            Runs::Program(spec) => {
                let words = std::iter::once(spec.program).chain(spec.args);
                let words = words.map(OsString::from).collect();
                (words, spec.env_remove, spec.env)
            }
        };
        Ok(TerminalCommand {
            words: command_in(&folder, words, &removed, tools),
            environment,
            folder,
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Opens a terminal of the desktop.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct OpenTerminal {
    /// The program that the user has chosen, or nothing, and its arguments.
    pub(crate) executable: String,
    pub(crate) arguments: Vec<String>,
    pub(crate) folder: RawPath,
    /// What runs in the terminal.
    pub(crate) command: Vec<OsString>,
}

impl Work for OpenTerminal {
    const NAME: &'static str = "open a terminal of the desktop";
    type Request = Never;
    /// The program was started.
    type Event = ();
    /// Why there is no terminal.
    type Answer = Result<(), String>;

    fn run(self, place: &Place, link: &Link<Never, ()>) -> Self::Answer {
        let (folder, command) = match place.shared::<Reached>().next() {
            // The folder is there as well, so the terminal begins at home.
            Some(reached) => {
                let way = reached.way().ok_or("The project was not reached yet")?;
                (
                    std::env::home_dir().unwrap_or_else(|| "/".into()),
                    way.in_terminal(&self.command)?,
                )
            }
            None => (self.folder.to_path_buf(), self.command),
        };
        let path = std::env::var_os("PATH");
        let find = |name: &str| programs::find(place, name, path.as_deref()?);
        let (program, args) = launcher(&self.executable, &self.arguments, &folder, find)?;
        let args = args.into_iter().chain(command);
        let ended = programs::launch(place, &program, args, &folder)?;
        link.tell(());
        let program = program.display();
        select! {
            recv(ended) -> status => match status {
                Ok(Ok(status)) if status.success() => Ok(()),
                Ok(Ok(status)) => Err(format!("{program} exited with {status}")),
                Ok(Err(error)) => Err(format!("Cannot wait for {program}: {error}")),
                Err(_) => Ok(()),
            },
            // The terminal goes on when RetroWork closes.
            recv(link.requests()) -> _ => Ok(()),
        }
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// The program that opens a terminal in `directory`, with the arguments that come
/// before the command in it. `find` looks for a program by its name.
fn launcher(
    configured: &str,
    arguments: &[String],
    directory: &Path,
    find: impl Fn(&str) -> Option<PathBuf>,
) -> Result<(PathBuf, Vec<OsString>), String> {
    if !configured.is_empty() {
        let program = if configured.contains('/') {
            std::path::absolute(configured)
                .map_err(|error| format!("Cannot resolve {configured}: {error}"))?
        } else {
            find(configured).ok_or_else(|| {
                format!("Configured terminal executable {configured} was not found on PATH")
            })?
        };
        let args = arguments.iter().map(|argument| match argument.as_str() {
            "{directory}" => directory.into(),
            other => other.into(),
        });
        return Ok((program, args.collect()));
    }
    if let Some(program) = find("xdg-terminal-exec") {
        let mut argument = OsString::from("--dir=");
        argument.push(directory);
        return Ok((program, vec![argument, "--".into()]));
    }
    if let Some(program) = find("cosmic-term") {
        let folder = ["--no-daemon", "--working-directory"].map(OsString::from);
        let args = folder.into_iter().chain([directory.into(), "--".into()]);
        return Ok((program, args.collect()));
    }
    if let Some(program) = find("xterm") {
        return Ok((program, vec!["-e".into()]));
    }
    Err("No external terminal found. Set terminal.executable in user settings or install xdg-terminal-exec, cosmic-term or xterm.".into())
}

/// The command that starts `program`, which its arguments follow, in `directory`
/// without the variables `removed` and with the changes of `environment`.
fn command_in(
    directory: &Path,
    program: impl IntoIterator<Item = OsString>,
    removed: &[String],
    environment: BTreeMap<&'static str, Option<OsString>>,
) -> Vec<OsString> {
    // A terminal server can ignore the launcher's environment and directory.
    // Put both on the command that runs inside the terminal. Not every `env` can change
    // the directory.
    let mut command = Vec::from(["/bin/sh", "-c", r#"cd "$0" && exec "$@""#].map(OsString::from));
    command.extend([directory.into(), "/usr/bin/env".into()]);
    let without_value = environment.iter().filter(|(_, value)| value.is_none());
    let removed = removed.iter().map(String::as_str);
    let removed = removed.chain(without_value.map(|(name, _)| *name));
    command.extend(removed.flat_map(|name| [OsString::from("-u"), name.into()]));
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
    use std::{fs, os::unix::fs::PermissionsExt as _, process::Command};

    use retrowork_host::{
        files::Memory,
        reach::Way,
        work::{Told, Works},
    };

    use super::*;

    #[test]
    fn a_shell_and_a_program_start_in_their_folder() {
        let place = Place::without_programs(Arc::new(Memory::new()), Works::default());
        let words = |command: &TerminalCommand| -> Vec<_> {
            let words = command.words.iter();
            words.map(|it| it.to_str().unwrap().to_owned()).collect()
        };
        let at = |folder: Option<&str>| ShellPlace {
            folder: folder.map(|folder| Path::new(folder).into()),
            project: None,
        };

        let shell = at(Some("/project")).shell(Some("/bin/fish".into()));
        let shell = shell.answer(&place).unwrap();
        let begin = [
            "/bin/sh",
            "-c",
            r#"cd "$0" && exec "$@""#,
            "/project",
            "/usr/bin/env",
        ];
        assert_eq!(words(&shell), [&begin[..], &["/bin/fish", "-i"]].concat());
        assert_eq!(*shell.folder, *Path::new("/project"));

        let mut spec = ProcessSpec::new("cargo", "/project").args(["run"]);
        spec.env.insert("LEVEL".into(), "1".into());
        spec.env_remove.push("SECRET".into());
        let program = FindTerminalCommand {
            place: at(Some("/project")),
            runs: Runs::Program(Box::new(spec)),
        };
        let program = program.answer(&place).unwrap();
        let expected = [&begin[..], &["-u", "SECRET", "cargo", "run"]].concat();
        assert_eq!(words(&program), expected);
        let environment = BTreeMap::from([("LEVEL".into(), "1".into())]);
        assert_eq!(program.environment, environment);

        let at_home = at(None).shell(None).answer(&place).unwrap();
        let home = std::env::home_dir().unwrap_or_else(|| "/".into());
        assert_eq!(*at_home.folder, *home);
    }

    fn executable(folder: &Path, name: &str) -> PathBuf {
        let file = folder.join(name);
        fs::write(&file, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        file
    }

    #[test]
    fn discovers_launchers_and_keeps_configured_arguments_literal() {
        let directory = Path::new("/project/space λ $;[]");
        let arguments = ["--where".into(), "{directory}".into(), "$HOME;*".into()];
        let open = |configured: &str, installed: &[&str]| {
            let find =
                |name: &str| (installed.contains(&name)).then(|| Path::new("/bin").join(name));
            let (program, args) = launcher(configured, &arguments, directory, find)?;
            let args = args.iter().map(|word| word.to_str().unwrap().to_owned());
            Ok::<_, String>((program.display().to_string(), args.collect::<Vec<_>>()))
        };
        let all = ["xterm", "cosmic-term", "xdg-terminal-exec"];
        for (configured, installed, program, args) in [
            (
                "xterm",
                &all[..],
                "/bin/xterm",
                &["--where", "/project/space λ $;[]", "$HOME;*"][..],
            ),
            (
                "",
                &all[..],
                "/bin/xdg-terminal-exec",
                &["--dir=/project/space λ $;[]", "--"][..],
            ),
            (
                "",
                &all[..2],
                "/bin/cosmic-term",
                &[
                    "--no-daemon",
                    "--working-directory",
                    "/project/space λ $;[]",
                    "--",
                ][..],
            ),
            ("", &all[..1], "/bin/xterm", &["-e"][..]),
        ] {
            let (found, given) = open(configured, installed).unwrap();
            assert_eq!(
                (found.as_str(), given),
                (
                    program,
                    args.iter().map(|word| (*word).to_owned()).collect()
                )
            );
        }
        let own = open("own/terminal", &[]).unwrap().0;
        let here = std::env::current_dir().unwrap().join("own/terminal");
        assert_eq!(own, here.display().to_string());
        for (configured, problem) in [
            (
                "missing",
                "Configured terminal executable missing was not found",
            ),
            ("", "No external terminal found"),
        ] {
            assert!(open(configured, &[]).unwrap_err().starts_with(problem));
        }
    }

    /// Opens a terminal with a chosen program. Returns whether it was started, and
    /// how it ended.
    fn opened(executable: &str, arguments: &[&str]) -> (bool, Result<(), String>) {
        let mut works = Works::default();
        works.add::<OpenTerminal>();
        opened_with(works, executable, arguments)
    }

    fn opened_with(
        works: Works,
        executable: &str,
        arguments: &[&str],
    ) -> (bool, Result<(), String>) {
        let folder = tempfile::tempdir().unwrap();
        let open = OpenTerminal {
            executable: executable.into(),
            arguments: arguments.iter().map(|word| (*word).to_owned()).collect(),
            folder: folder.path().into(),
            command: vec!["a shell".into()],
        };
        let (sender, told) = crossbeam_channel::unbounded();
        let sink = Arc::new(move |told| sender.send(told).is_ok());
        let _running = Place::this_computer(works).start(open, sink).unwrap();
        let mut was_started = false;
        loop {
            match told
                .recv_timeout(std::time::Duration::from_secs(20))
                .unwrap()
            {
                Told::Event(()) => was_started = true,
                Told::Ended(answer) => return (was_started, answer),
            }
        }
    }

    #[test]
    fn a_terminal_here_has_a_shell_where_the_project_is() {
        let folder = tempfile::tempdir().unwrap();
        let said = folder.path().join("said");
        let script = format!("printf '%s|' \"$PWD\" \"$@\" > '{}'", said.display());
        let reached = Reached::default();
        let open = || {
            let mut works = Works::default();
            works.add::<OpenTerminal>().share(reached.clone());
            opened_with(works, "/bin/sh", &["-c", &script, "sh"])
        };
        assert_eq!(
            open(),
            (false, Err("The project was not reached yet".into()))
        );
        reached.set(Way {
            program: "podman".into(),
            args: ["exec", "-i", "tools"].map(Into::into).into(),
            takes_text: false,
        });
        assert_eq!(open(), (true, Ok(())));
        let home = std::env::home_dir().unwrap();
        let expected = format!("{}|podman|exec|-it|tools|a shell|", home.display());
        assert_eq!(fs::read_to_string(said).unwrap(), expected);
    }

    #[test]
    fn a_terminal_that_cannot_open_says_why() {
        let shell = |script| opened("/bin/sh", &["-c", script, "sh"]);
        assert_eq!(shell("test \"$1\" = 'a shell'"), (true, Ok(())));
        let failed = Err("/bin/sh exited with exit status: 23".into());
        assert_eq!(shell("exit 23"), (true, failed));
        let (was_started, missing) = opened("/no/such/terminal", &[]);
        assert!(!was_started);
        assert!(
            missing
                .unwrap_err()
                .starts_with("Cannot start /no/such/terminal: ")
        );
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
export ACTIVE_RUN_SECRET=secret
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
                    &["ACTIVE_RUN_SECRET".into()],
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
