//! Finds the helper on another computer or in a container, for a window.
//!
//! All that has to be there is a shell. The helper is copied through it when it is
//! missing, so a new version of RetroWork brings its own one.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{BufRead as _, BufReader, Read as _, Write as _},
    os::unix::ffi::{OsStrExt as _, OsStringExt as _},
    path::{Path, PathBuf},
    process::{ChildStdin, ChildStdout},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::{
    files::Files,
    line::{Break, Line},
    place::Place,
    session::{ENDED, FAILED, GO_ON, MARK, NOTE, READY, START},
    task::{Process, ProcessSpec, TaskOutcome},
};

/// Runs the helper where the project is.
const START_HELPER: &str = include_str!("start-helper.sh");

/// Follows the mark, before the kind of computer whose helper is to be sent.
const WANTED: &str = "wanted: ";

/// Most bytes that a shell may print before the helper says something.
const MAX_NOISE: u64 = 1024 * 1024;

/// How long the last errors of a program that has ended may take to arrive.
const ERROR_LIMIT: Duration = Duration::from_secs(1);

/// How to run a shell where the project is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Way {
    /// The program that does so.
    pub program: String,
    /// What it has to know before the shell's own words.
    pub args: Vec<String>,
    /// It gives a login shell one text instead of words to a program.
    pub takes_text: bool,
}

impl Way {
    /// To a computer that the user's `ssh` knows by this name.
    pub fn ssh(host: &str) -> Self {
        let args = [
            "-T",
            // The user's settings may start another program there.
            "-oRemoteCommand=none",
            // A shared connection would end with this window for others too, or hang here
            // for as long as it hangs there.
            "-oControlPath=none",
            // A terminal of the user can have the ports already that their settings forward.
            "-oExitOnForwardFailure=no",
            // Sees within seconds that the network is gone.
            "-oServerAliveInterval=5",
            "-oServerAliveCountMax=3",
            "-oCompression=yes",
            "--",
            host,
        ];
        Self {
            program: "ssh".into(),
            args: args.map(Into::into).into(),
            takes_text: true,
        }
    }

    /// What starts a program there from a terminal here. The program and its arguments are
    /// `words`, which must not have a zero byte.
    pub fn in_terminal(&self, words: &[OsString]) -> Result<Vec<OsString>, String> {
        let args = self.args.iter().map(|arg| match arg.as_str() {
            // The helper must not have a terminal, and this program needs one.
            "-T" => "-t",
            "-i" => "-it",
            other => other,
        });
        let mut command: Vec<OsString> = vec![(&self.program).into()];
        command.extend(args.map(OsString::from));
        if self.takes_text {
            let text = shlex::bytes::try_join(words.iter().map(|word| word.as_bytes()));
            command.push(OsString::from_vec(text.map_err(|error| error.to_string())?));
        } else {
            command.extend(words.iter().cloned());
        }
        Ok(command)
    }

    fn command(&self, script: &str, folder: &Path) -> ProcessSpec {
        let mut args = self.args.clone();
        if self.takes_text {
            // Every shell reads this in the same way.
            debug_assert!(!script.contains(['\'', '!', '\\', '\n']), "{script}");
            args.push(format!("exec /bin/sh -c '{script}'"));
        } else {
            args.extend(["/bin/sh", "-c", script].map(Into::into));
        }
        ProcessSpec::new(&self.program, folder).args(args)
    }
}

/// The helpers that come with RetroWork.
#[derive(Clone, Debug, Default)]
pub struct Helpers {
    folder: PathBuf,
    /// What they say when they were made for this RetroWork.
    version: String,
    /// Those for each kind of computer, by what `uname -sm` says.
    known: BTreeMap<&'static str, Helper>,
}

#[derive(Clone, Debug)]
struct Helper {
    path: PathBuf,
    size: u64,
    /// Stands for the content.
    name: String,
}

impl Helpers {
    /// The helpers in `folder`. They have to say this `version`.
    pub fn find(files: &Files, folder: &Path, version: &str) -> std::io::Result<Self> {
        let mut known = BTreeMap::new();
        for (kind, machine) in [("Linux x86_64", "x86_64"), ("Linux aarch64", "aarch64")] {
            let path = folder.join(format!("retrowork-helper-{machine}"));
            let program = match files.read(&path) {
                Ok(program) => program,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let digest = Sha256::digest(&program);
            let name = digest[..10].iter().map(|byte| format!("{byte:02x}"));
            let helper = Helper {
                path,
                size: program.len() as u64,
                name: name.collect(),
            };
            known.insert(kind, helper);
        }
        Ok(Self {
            folder: folder.to_owned(),
            version: version.into(),
            known,
        })
    }

    /// Runs the helper, or asks for it if this version was never there.
    fn script(&self, session: &Session) -> String {
        let known: String = (self.known.iter())
            .map(|(kind, helper)| format!("\"{kind}\") echo helper-{};; ", helper.name))
            .collect();
        let words = session.words().join(" ");
        let given = format!(
            "known() {{ case \"$1\" in {known} esac; }}; mark=\"{MARK}\"; wanted=\"{WANTED}\"; \
             failed=\"{FAILED}\"; set -- {words};"
        );
        let lines = START_HELPER.lines().map(str::trim);
        let lines = lines.filter(|line| !line.is_empty() && !line.starts_with('#'));
        [&*given]
            .into_iter()
            .chain(lines)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Which process does the works of a window. The names consist of letters and digits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Session {
    /// One that is started now.
    New {
        /// It is known under this name from now on.
        name: String,
        /// Those that were left before, which end.
        before: Vec<String>,
    },
    /// The one that was started under this name.
    Known(String),
}

impl Session {
    /// What the helper is started with.
    fn words(&self) -> Vec<&str> {
        match self {
            Self::New { name, before } => {
                let mut words = vec![START, name];
                words.extend(before.iter().map(String::as_str));
                words
            }
            Self::Known(name) => vec![GO_ON, name],
        }
    }
}

/// What happens before the helper is there.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Step {
    /// The helper is copied, which has so many bytes.
    Copies(u64),
    /// Something that the user should know.
    Note(String),
}

/// Why there is no connection.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Unreached {
    /// The other end was not reached or does not answer any more. It can work later.
    Away(String),
    /// The other end cannot be used as it is.
    Unfit(String),
    /// The process that did the works has ended, and they with it.
    Ended(String),
}

/// The way that led to the helper of a window the last time.
#[derive(Clone, Debug, Default)]
pub struct Reached(Arc<Mutex<Option<Way>>>);

impl Reached {
    /// Keeps the way that led there now.
    pub fn set(&self, way: Way) {
        *(self.0.lock()).unwrap_or_else(PoisonError::into_inner) = Some(way);
    }

    /// Nothing before the first connection.
    pub fn way(&self) -> Option<Way> {
        (self.0.lock())
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// A connection with the helper that begins.
pub struct Reaching {
    /// The name of the program that leads there.
    program: String,
    process: Process,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    /// What the program has said until the helper was there.
    said: Vec<String>,
}

impl Reaching {
    /// Starts the program that leads there.
    pub fn start(
        place: &Place,
        way: &Way,
        helpers: &Helpers,
        session: &Session,
        environment: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, String> {
        let mut spec = way.command(&helpers.script(session), &std::env::temp_dir());
        spec.env.extend(environment);
        let (process, input, output) = Process::start(place, &spec)?;
        Ok(Self {
            program: way.program.clone(),
            process,
            input,
            output: BufReader::new(output),
            said: Vec::new(),
        })
    }

    /// The program that leads there. The connection ends with it.
    pub fn process(&self) -> &Process {
        &self.process
    }

    /// Waits until the helper is there, and copies it if it is missing.
    pub fn wait(
        &mut self,
        files: &Files,
        helpers: &Helpers,
        mut told: impl FnMut(Step),
    ) -> Result<(), Unreached> {
        loop {
            let said = self.next()?;
            if let Some(version) = said.strip_prefix(READY) {
                if version == helpers.version {
                    self.said = self.process.stderr_snapshot();
                    return Ok(());
                }
                let folder = helpers.folder.display();
                return Err(Unreached::Unfit(format!(
                    "the helper in {folder} belongs to another version of RetroWork"
                )));
            } else if let Some(kind) = said.strip_prefix(WANTED) {
                let helper = helpers.known.get(kind);
                let helper =
                    helper.ok_or_else(|| Unreached::Unfit(format!("no helper for {kind}")))?;
                told(Step::Copies(helper.size));
                self.copy(files, helper)?;
            } else if let Some(note) = said.strip_prefix(NOTE) {
                told(Step::Note(note.into()));
            } else if let Some(reason) = said.strip_prefix(ENDED) {
                return Err(Unreached::Ended(reason.into()));
            } else if let Some(reason) = said.strip_prefix(FAILED) {
                return Err(Unreached::Unfit(reason.into()));
            }
        }
    }

    /// The next line that is meant for RetroWork, without its mark.
    fn next(&mut self) -> Result<String, Unreached> {
        loop {
            let mut line = Vec::new();
            let _ = (&mut self.output)
                .take(MAX_NOISE)
                .read_until(b'\n', &mut line);
            if !line.ends_with(b"\n") {
                return Err(self.away());
            }
            let line = String::from_utf8_lossy(&line);
            if let Some(said) = line.trim_end().strip_prefix(MARK) {
                return Ok(said.into());
            }
        }
    }

    fn copy(&mut self, files: &Files, helper: &Helper) -> Result<(), Unreached> {
        let failed = |error| Unreached::Unfit(format!("cannot read the helper: {error}"));
        let program = files.read(&helper.path).map_err(failed)?;
        // If the other end does not take it, what comes from there next says why.
        let _ = writeln!(self.input, "{}", program.len())
            .and_then(|()| self.input.write_all(&program))
            .and_then(|()| self.input.flush());
        Ok(())
    }

    /// Carries the stream until the connection ends. `Ok` stands for the end of the stream.
    pub fn carry(mut self, line: &Line) -> Result<(), Unreached> {
        match line.carry(&mut self.output, &mut self.input) {
            Ok(()) => Ok(()),
            Err(Break::Foreign) => Err(Unreached::Ended(Break::Foreign.to_string())),
            Err(Break::Ended(_) | Break::Replaced) => Err(self.away()),
        }
    }

    /// Why the program that leads there has ended.
    fn away(&self) -> Unreached {
        let outcome = self.process.wait(ERROR_LIMIT);
        self.process.kill();
        let said = self.process.stderr_tail(ERROR_LIMIT);
        // What was said on the way there is not why a connection has ended.
        let said = said.strip_prefix(&*self.said).unwrap_or(&said);
        let said = said.iter().map(|line| line.trim());
        let said: Vec<_> = said.filter(|line| !line.is_empty()).collect();
        Unreached::Away(match (said.is_empty(), outcome) {
            (false, _) => said.join("\n"),
            (_, Some(TaskOutcome::Exited(code))) if code != 0 => {
                format!("{} ended with code {code}", self.program)
            }
            _ => "the connection has ended".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_gets_a_terminal_of_this_computer() {
        let words = ["/bin/sh", "-c", "cd \"$0\"", "/a b"].map(OsString::from);
        let command = |way: Way| {
            let command = way.in_terminal(&words).unwrap();
            let command = command.into_iter().map(|word| word.into_string().unwrap());
            command.collect::<Vec<_>>()
        };
        let tools = Way {
            program: "podman".into(),
            args: ["exec", "-i", "tools"].map(Into::into).into(),
            takes_text: false,
        };
        let container = [
            "podman",
            "exec",
            "-it",
            "tools",
            "/bin/sh",
            "-c",
            "cd \"$0\"",
            "/a b",
        ];
        assert_eq!(command(tools), container);
        let ssh = command(Way::ssh("host"));
        assert_eq!(ssh[..2], ["ssh", "-t"]);
        assert_eq!(
            ssh[ssh.len() - 3..],
            ["--", "host", "/bin/sh -c 'cd \"$0\"' '/a b'"]
        );
    }
}
