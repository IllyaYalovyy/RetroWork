//! Where projects can be, and which way leads there now.

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    path::{Path, PathBuf},
    time::Duration,
};

use retrowork_host::{
    place::Place,
    reach::{Unreached, Way},
    task::{ProcessSpec, TaskOutcome, capture_with_cancel},
    work::Cancellation,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    carry::There,
    window::agent::AGENT,
    window::devcontainer::{Made, project_of},
};

/// Before the path of a project in the name of its container.
pub(crate) const PROJECT: &str = "devcontainer:";

/// Most bytes that an engine may print about containers.
const MAX_BYTES: usize = 4 * 1024 * 1024;
/// How long an engine may take to tell something, and to start a container.
pub(crate) const TELL_LIMIT: Duration = Duration::from_secs(20);
const START_LIMIT: Duration = Duration::from_secs(60);

/// The labels in which tools for development containers keep what programs need there, and
/// the folder and the description of the project on this computer.
const METADATA: &str = "devcontainer.metadata";
pub(crate) const LOCAL_FOLDER: &str = "devcontainer.local_folder";
pub(crate) const DESCRIPTION: &str = "devcontainer.config_file";
/// The label that containers from the same file for Compose have in common.
const COMPOSED: &str = "com.docker.compose.project";

/// A computer or container with projects.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Target {
    /// The same way always leads there.
    Always(Way),
    /// A container.
    Container {
        /// The program that runs it, `podman` or `docker`.
        engine: String,
        /// What that calls it.
        name: String,
    },
    /// The container that a project describes: the folder of the project, or the file with
    /// the description if it has several.
    Project(PathBuf),
}

impl Target {
    /// Reads what a user calls a place for projects: `podman:NAME` or `docker:NAME` for a
    /// container, `devcontainer:PATH` for the one that a project describes, or else a
    /// computer as `ssh` takes it.
    pub fn named(name: &str) -> Result<Self, String> {
        if let Some(path) = name.strip_prefix(PROJECT) {
            let path = std::path::absolute(path);
            return path.map(Self::Project).map_err(|error| error.to_string());
        }
        let container = ["podman", "docker"].into_iter().find_map(|engine| {
            let name = name.strip_prefix(engine)?.strip_prefix(':')?;
            Some((engine, name))
        });
        let given = container.map_or(name, |(_, name)| name);
        if given.is_empty() || given.starts_with('-') || given.contains(char::is_whitespace) {
            return Err(format!("`{name}` is no name of a computer or container"));
        }
        Ok(match container {
            Some((engine, name)) => Self::Container {
                engine: engine.into(),
                name: name.into(),
            },
            None => Self::Always(Way::ssh(name)),
        })
    }

    /// Names the same target in any folder. The user has `typed` another name for it.
    pub fn name(&self, typed: &str) -> String {
        match self {
            Self::Project(named) => format!("{PROJECT}{}", named.display()),
            _ => typed.to_owned(),
        }
    }

    /// What the user reads for a target that they call `name`.
    pub fn title(&self, name: &str) -> String {
        match self {
            Self::Project(named) => {
                let folder = project_of(named);
                let folder = folder.file_name().unwrap_or(folder.as_os_str());
                format!("{} (container)", folder.display())
            }
            _ => name.to_owned(),
        }
    }
}

/// How a container is entered, and what its description wants.
pub(crate) struct Entrance {
    pub way: Way,
    /// Ports there that the user needs here.
    pub ports: Vec<There>,
    /// Finds the containers that are only there for the window, as a filter for the list of
    /// the engine.
    pub only_for_window: Option<String>,
}

/// A program that runs containers.
pub(crate) struct Engine<'a> {
    pub place: &'a Place,
    /// `podman`, `docker`, or something that takes the same words.
    pub program: &'a str,
    /// Ends what it does.
    pub over: &'a Cancellation,
}

impl Engine<'_> {
    /// Fails when it cannot be used, for example because the service behind it does not run.
    pub fn answers(&self) -> Result<(), String> {
        self.run(&["version"], TELL_LIMIT).map(drop)
    }

    /// Returns what it prints, or else why it failed.
    pub fn run(&self, words: &[&str], limit: Duration) -> Result<String, String> {
        let home = env::home_dir().unwrap_or_else(|| "/".into());
        let spec = ProcessSpec::new(self.program, home).args(words.iter().copied());
        let ended = capture_with_cancel(self.place, &spec, MAX_BYTES, limit, self.over)?;
        match (ended.outcome, ended.stderr.trim()) {
            (TaskOutcome::Exited(0), _) => Ok(ended.stdout),
            (_, "") => Err(format!("{} failed", spec.command_line())),
            (_, said) => Err(said.to_owned()),
        }
    }

    /// Ends the containers with these labels and all that runs in them, and forgets them.
    pub fn delete(&self, labels: &[(&str, &Path)]) -> Result<(), String> {
        let mut words = ["ps", "--all", "--quiet"].map(String::from).to_vec();
        for (name, path) in labels {
            words.extend([
                "--filter".into(),
                format!("label={name}={}", path.display()),
            ]);
        }
        let words = words.iter().map(String::as_str).collect::<Vec<_>>();
        for id in self.run(&words, TELL_LIMIT)?.split_whitespace() {
            self.run(&["rm", "--force", id], START_LIMIT)?;
        }
        Ok(())
    }

    /// Finds the way into a container that was made for a project. Programs there find an
    /// SSH agent at `agent`, unless the container brings its own.
    pub fn enter_made(
        &self,
        made: &Made,
        agent: Option<&Path>,
        begins: bool,
    ) -> Result<Entrance, Unreached> {
        let mut container = self.find(&made.id, made.folder.as_deref(), begins, || {})?;
        container.user = made.user.clone().or(container.user);
        if let Some(agent) = agent.filter(|_| !container.has_agent) {
            let agent = agent.display().to_string();
            container.variables.insert(AGENT.into(), agent);
        }
        Ok(self.entrance(&made.id, container))
    }

    /// Finds the way into a container. One that has stopped is started when a window
    /// `begins`, which `starts` hears of. Later the user has stopped it, and the works of
    /// the window ended with it.
    pub fn enter(
        &self,
        name: &str,
        begins: bool,
        starts: impl FnOnce(),
    ) -> Result<Entrance, Unreached> {
        let container = self.find(name, None, begins, starts)?;
        Ok(self.entrance(name, container))
    }

    fn entrance(&self, name: &str, mut container: Container) -> Entrance {
        Entrance {
            ports: std::mem::take(&mut container.ports),
            only_for_window: container.stops.then(|| match &container.composed {
                Some(name) => format!("label={COMPOSED}={name}"),
                None => format!("id={}", container.id),
            }),
            way: Way {
                program: self.program.into(),
                args: container.words(name),
                takes_text: false,
            },
        }
    }

    /// Asks about a container that runs, or that is started for this. The project is in
    /// `folder` there, if that is known.
    fn find(
        &self,
        name: &str,
        folder: Option<&Path>,
        begins: bool,
        starts: impl FnOnce(),
    ) -> Result<Container, Unreached> {
        let gone = |reason: &str| Unreached::Ended(format!("the container {reason}"));
        let described = self.run(&["container", "inspect", name], TELL_LIMIT);
        let described = described.map_err(|reason| {
            let is_missing = reason.to_lowercase().contains("no such container");
            match (begins, is_missing) {
                (true, _) => Unreached::Unfit(reason),
                (false, true) => gone("was removed"),
                (false, false) => Unreached::Away(reason),
            }
        })?;
        let container = Container::read(&described, folder, |name| env::var(name).ok());
        let container = container.ok_or_else(|| {
            let program = self.program;
            Unreached::Unfit(format!("{program} does not describe the container {name}"))
        })?;
        match container.state {
            State::Runs => {}
            State::Pauses => return Err(Unreached::Away("the container is paused".into())),
            State::Stopped if begins => {
                starts();
                (self.run(&["start", name], START_LIMIT)).map_err(Unreached::Unfit)?;
            }
            State::Stopped => return Err(gone("has stopped")),
        }
        Ok(container)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Runs,
    Pauses,
    Stopped,
}

/// What an engine tells about a container.
#[derive(Debug, PartialEq, Eq)]
struct Container {
    id: String,
    state: State,
    /// Who works there, if that is not the user of its first program.
    user: Option<String>,
    /// Where the project is, if the container was made for one.
    folder: Option<PathBuf>,
    /// What programs need besides the variables of the container.
    variables: BTreeMap<String, String>,
    /// Whether programs there already know an SSH agent.
    has_agent: bool,
    /// What the user needs here, such as the page of a program there.
    ports: Vec<There>,
    /// Whether it is to stop with the window of its project.
    stops: bool,
    /// What it has in common with others that belong to the same project.
    composed: Option<String>,
}

impl Container {
    /// Reads what `inspect` prints. Without a `folder`, it can say itself where the project
    /// is. `here` gives the variables of this program.
    fn read(
        text: &str,
        folder: Option<&Path>,
        here: impl Fn(&str) -> Option<String>,
    ) -> Option<Self> {
        let described: Value = serde_json::from_str(text).ok()?;
        let container = described.get(0)?;
        let is = |state: &str| container["State"][state].as_bool();
        let state = match (is("Paused"), is("Running")?) {
            (Some(true), _) => State::Pauses,
            (_, true) => State::Runs,
            (_, false) => State::Stopped,
        };
        let config = &container["Config"];
        let there = |name: &str| {
            let variables = config["Env"].as_array()?.iter().filter_map(Value::as_str);
            let mut variables = variables.filter_map(|variable| variable.split_once('='));
            let found = variables.find(|(known, _)| *known == name);
            found.map(|(_, value)| value.to_owned())
        };
        let label = |name: &str| config["Labels"][name].as_str();
        let metadata = label(METADATA).and_then(|text| serde_json::from_str(text).ok());
        let parts = match metadata {
            Some(Value::Array(parts)) => parts,
            Some(part) => vec![part],
            None => Vec::new(),
        };
        // Each part adds to those before it.
        let last = |name: &str| parts.iter().rev().find_map(|part| part[name].as_str());
        let ports = (parts.iter()).filter_map(|part| part["forwardPorts"].as_array());
        let ports = ports.flatten().filter_map(|port| match port {
            Value::String(port) => There::read(port),
            port => There::read(&port.to_string()),
        });
        let folder_here = label(LOCAL_FOLDER).map(Path::new);
        let folder =
            (folder.map(Path::to_owned)).or_else(|| mounted(folder_here?, &container["Mounts"]));
        let known = |name: &str| {
            named_folder(name, folder_here, folder.as_deref())
                .or_else(|| named_variable(name, &here, there))
        };
        let mut variables = BTreeMap::new();
        for (name, value) in (parts.iter())
            .filter_map(|part| part["remoteEnv"].as_object())
            .flatten()
        {
            match value.as_str() {
                Some(value) => variables.insert(name.clone(), fill(value, known)),
                None => variables.remove(name),
            };
        }
        Some(Self {
            id: container["Id"].as_str().unwrap_or_default().to_owned(),
            state,
            user: last("remoteUser").map(Into::into),
            folder,
            has_agent: variables.contains_key(AGENT) || there(AGENT).is_some(),
            variables,
            ports: ports.collect::<BTreeSet<_>>().into_iter().collect(),
            stops: last("shutdownAction") != Some("none"),
            composed: label(COMPOSED).map(Into::into),
        })
    }

    /// What runs a program in the container that the engine calls `name`.
    fn words(self, name: &str) -> Vec<String> {
        let mut words = vec!["exec".to_owned(), "-i".into()];
        let folder = self.folder.map(|folder| folder.display().to_string());
        for (option, value) in [("-u", self.user), ("-w", folder)] {
            words.extend((value.into_iter()).flat_map(|value| [option.to_owned(), value]));
        }
        for (name, value) in self.variables {
            words.extend(["-e".to_owned(), format!("{name}={value}")]);
        }
        words.push(name.into());
        words
    }
}

/// Where a container has a `folder` of this computer.
fn mounted(folder: &Path, mounts: &Value) -> Option<PathBuf> {
    let found = mounts.as_array()?.iter().filter_map(|mount| {
        let below = folder.strip_prefix(mount["Source"].as_str()?).ok()?;
        let there = Path::new(mount["Destination"].as_str()?).join(below);
        // Joined with nothing, it would end with a slash.
        Some((below.components().count(), there.components().collect()))
    });
    let nearest = found.min_by_key(|(depth, _): &(usize, PathBuf)| *depth);
    nearest.map(|(_, there)| there)
}

/// The folder of the project that a description means with `name`. It has one path `here`
/// and one `there` in the container.
fn named_folder(name: &str, here: Option<&Path>, there: Option<&Path>) -> Option<String> {
    let path = |path: &Path| path.display().to_string();
    let last = |path: &Path| Some(path.file_name()?.display().to_string());
    match name {
        "localWorkspaceFolder" => here.map(path),
        "localWorkspaceFolderBasename" => here.and_then(last),
        "containerWorkspaceFolder" => there.map(path),
        "containerWorkspaceFolderBasename" => there.and_then(last),
        _ => None,
    }
}

/// The variable that a description means with a `name` such as `localEnv:HOME`. In
/// `containerEnv:EDITOR:vi`, the end counts if there is none.
fn named_variable(
    name: &str,
    here: impl Fn(&str) -> Option<String>,
    there: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let (kind, name) = name.split_once(':')?;
    let (name, or) = name.split_once(':').unwrap_or((name, ""));
    let value = match kind {
        "localEnv" | "env" => here(name),
        "containerEnv" => there(name),
        _ => return None,
    };
    Some(value.unwrap_or_else(|| or.to_owned()))
}

/// Puts what is `known` into a text that has names for it, such as `${containerEnv:PATH}`.
/// Other names stay as they are.
fn fill(text: &str, known: impl Fn(&str) -> Option<String>) -> String {
    let mut filled = String::new();
    let mut rest = text;
    while let Some((before, from)) = rest.split_once("${") {
        filled += before;
        let Some((name, after)) = from.split_once('}') else {
            return filled + "${" + from;
        };
        match known(name) {
            Some(value) => filled += &value,
            None => filled.extend(["${", name, "}"]),
        }
        rest = after;
    }
    filled + rest
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_name_stands_for_a_container_or_a_computer() {
        let container = |engine: &str, name: &str| Target::Container {
            engine: engine.into(),
            name: name.into(),
        };
        let ssh = |name: &str| Target::Always(Way::ssh(name));
        for (name, target) in [
            ("podman:tools", container("podman", "tools")),
            ("docker:a-b_1", container("docker", "a-b_1")),
            ("me@example.org", ssh("me@example.org")),
            ("ssh://me@host:2222", ssh("ssh://me@host:2222")),
            // A computer can have this name.
            ("podman", ssh("podman")),
            ("devcontainer:/a/b", Target::Project("/a/b".into())),
        ] {
            assert_eq!(Target::named(name).unwrap(), target);
        }
        for name in ["", "-oProxyCommand=x", "podman:", "docker:-v", "two words"] {
            assert!(Target::named(name).is_err(), "{name}");
        }
    }

    #[test]
    fn a_container_of_a_project_is_called_after_it() {
        for (name, title) in [
            ("devcontainer:/work/app", "app (container)"),
            (
                "devcontainer:/work/app/.devcontainer/go/devcontainer.json",
                "app (container)",
            ),
            ("devcontainer:/", "/ (container)"),
            ("podman:tools", "podman:tools"),
            ("me@example.org", "me@example.org"),
        ] {
            assert_eq!(Target::named(name).unwrap().title(name), title);
        }
    }

    /// Reads a container with these labels that has the folders of `/work` here in `/w`.
    fn container(labels: Value) -> Container {
        container_with(labels, None)
    }

    fn container_with(labels: Value, folder: Option<&Path>) -> Container {
        let described = json!([{
            "State": { "Status": "running", "Running": true, "Paused": false },
            "Config": { "User": "", "Env": ["PATH=/usr/bin:/bin", "HOME=/root"], "Labels": labels },
            "Mounts": [
                { "Source": "/", "Destination": "/all" },
                { "Source": "/work", "Destination": "/w" },
                { "Type": "volume", "Name": "x", "Destination": "/x" },
            ],
        }]);
        let here = |name: &str| (name == "EDITOR").then(|| "vi".to_owned());
        Container::read(&described.to_string(), folder, here).unwrap()
    }

    #[test]
    fn a_container_for_development_says_who_works_there_and_with_what() {
        let metadata = json!([
            { "id": "a feature", "remoteEnv": { "TOOLS": "/old", "GONE": "x" } },
            { "remoteUser": "root" },
            { "remoteUser": "dev", "remoteEnv": {
                "TOOLS": "/opt/tools",
                "GONE": null,
                "PATH": "${containerEnv:PATH}:/opt/tools/bin",
                "EDITOR": "${localEnv:EDITOR} ${localEnv:MISSING:-R} ${containerEnv:MISSING}",
                "WHERE": "${containerWorkspaceFolder}/a ${other} ${unfinished",
            } },
        ]);
        let labels = json!({ METADATA: metadata.to_string(), LOCAL_FOLDER: "/work/app" });
        assert_eq!(
            container(labels).words("tools"),
            [
                "exec",
                "-i",
                "-u",
                "dev",
                "-w",
                "/w/app",
                "-e",
                "EDITOR=vi -R ",
                "-e",
                "PATH=/usr/bin:/bin:/opt/tools/bin",
                "-e",
                "TOOLS=/opt/tools",
                "-e",
                "WHERE=/w/app/a ${other} ${unfinished",
                "tools",
            ]
        );
        // The program that made it knows best where the project is.
        let names = "${localWorkspaceFolder} ${localWorkspaceFolderBasename} \
                     ${containerWorkspaceFolder} ${containerWorkspaceFolderBasename}";
        let metadata = json!({ "remoteEnv": { "NAMES": names } }).to_string();
        let labels = json!({ METADATA: metadata, LOCAL_FOLDER: "/work/app" });
        let made = container_with(labels.clone(), Some(Path::new("/src/main")));
        assert_eq!(made.variables["NAMES"], "/work/app app /src/main main");
        assert_eq!(made.folder.as_deref(), Some(Path::new("/src/main")));
        assert_eq!(
            container(labels).variables["NAMES"],
            "/work/app app /w/app app"
        );
        let labels = json!({ METADATA: metadata });
        assert_eq!(container(labels).variables["NAMES"], names);
        let metadata = json!([
            { "forwardPorts": [8080, "db:5432"], "shutdownAction": "none" },
            { "forwardPorts": [3000, 8080, "no port"], "remoteUser": 7 },
        ]);
        let wants = container(json!({ METADATA: metadata.to_string() }));
        let ports = wants.ports.iter().map(ToString::to_string);
        assert_eq!(ports.collect::<Vec<_>>(), ["db:5432", "3000", "8080"]);
        assert!(!wants.stops);
        let labels = json!({ COMPOSED: "app", METADATA: "[{}]" });
        let composed = container(labels);
        assert!(composed.stops);
        assert_eq!(composed.composed.as_deref(), Some("app"));
        // One part does not need a list.
        let labels = json!({ METADATA: r#"{ "remoteUser": "dev" }"#, LOCAL_FOLDER: "/work" });
        let words = container(labels).words("tools");
        assert_eq!(words, ["exec", "-i", "-u", "dev", "-w", "/w", "tools"]);
    }

    #[test]
    fn any_other_container_is_used_as_it_is() {
        for labels in [
            Value::Null,
            json!({ METADATA: "no JSON" }),
            json!({ METADATA: "[]" }),
            json!({ METADATA: "3", LOCAL_FOLDER: "no/path" }),
        ] {
            assert_eq!(container(labels).words("tools"), ["exec", "-i", "tools"]);
        }
        for text in ["", "[]", "{}", "[{}]"] {
            assert_eq!(Container::read(text, None, |_| None), None, "{text}");
        }
    }

    #[test]
    fn a_paused_container_does_not_count_as_stopped() {
        // One engine says that such a container runs, and the other one does not.
        for (state, expected) in [
            (json!({ "Running": true, "Paused": true }), State::Pauses),
            (json!({ "Running": false, "Paused": true }), State::Pauses),
            (json!({ "Running": false, "Paused": false }), State::Stopped),
            (json!({ "Running": true }), State::Runs),
        ] {
            let described = json!([{ "State": state }]).to_string();
            assert_eq!(
                Container::read(&described, None, |_| None).unwrap().state,
                expected
            );
        }
    }
}
