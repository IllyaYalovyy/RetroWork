//! Containers that projects describe.
//!
//! A file `devcontainer.json` says what the tools of a project need. The program
//! `devcontainer`, which comes from the authors of that format, makes the container and
//! starts it.

use std::{
    env,
    path::{Path, PathBuf},
    time::Duration,
};

use retrowork_host::{
    files::{Files, TemporaryFolder},
    place::Place,
    programs,
    reach::{Unreached, Way},
    task::{self, OutputLine, ProcessSpec, Stream},
    work::{Cancellation, Lost, Question},
};
use serde::{Deserialize, Serialize};

use crate::window::target::{DESCRIPTION, Engine, LOCAL_FOLDER, TELL_LIMIT};

const PROGRAM: &str = "devcontainer";
/// Where its installer puts it in the home folder.
const INSTALLED: &str = ".devcontainers/bin";
const MISSING: &str = "The program `devcontainer` makes the containers of projects, and it is \
                       not installed. https://github.com/devcontainers/cli says how to get it.";

const FOLDER: &str = ".devcontainer";
const FILE: &str = "devcontainer.json";

/// Stands for Podman under the name that it has here. The program waits until `events` tells
/// of the start of the container. Podman can need so long to begin to listen that it would
/// miss it, so it also tells what has happened since it was called.
const LISTENING_PODMAN: &str = r#"#!/bin/sh
if [ "$1" = events ]; then
    now=$(date +%s)
    shift
    set -- events --since "$now" "$@"
fi
exec "${0##*/}" "$@"
"#;

/// How long Git may take to tell or keep something.
const GIT_LIMIT: Duration = Duration::from_secs(10);

/// Most bytes of a line that the program prints, and most lines that are told at once.
const MAX_LINE: usize = 64 * 1024;
const MAX_LINES: usize = 200;
/// Most letters of a problem.
const MAX_PROBLEM: usize = 300;

/// The files that describe a container for the project at `root`. When it is a part of a
/// repository, they can be in a folder above it.
pub(crate) fn descriptions(files: &Files, root: &Path) -> Vec<PathBuf> {
    let last = repository(files, root).unwrap_or(root);
    (root.ancestors())
        .take_while(|folder| folder.starts_with(last))
        .map(|folder| in_folder(files, folder))
        .find(|found| !found.is_empty())
        .unwrap_or_default()
}

/// The folder of the repository that a folder is in.
fn repository<'a>(files: &Files, folder: &'a Path) -> Option<&'a Path> {
    (folder.ancestors()).find(|folder| files.exists(&folder.join(".git")))
}

/// Those directly for this folder, of which a user chooses one.
fn in_folder(files: &Files, folder: &Path) -> Vec<PathBuf> {
    let below = folder.join(FOLDER);
    let entries = files.read_dir(&below).into_iter().flatten().flatten();
    let mut others: Vec<_> = entries
        .map(|entry| below.join(entry.name).join(FILE))
        .collect();
    others.sort();
    let mut found = vec![below.join(FILE), folder.join(format!(".{FILE}"))];
    found.append(&mut others);
    found.retain(|file| files.is_file(file));
    found
}

/// The folder whose container a file describes, or the folder itself.
pub(crate) fn project_of(named: &Path) -> &Path {
    if named
        .extension()
        .is_none_or(|extension| extension != "json")
    {
        return named;
    }
    let mut above = named.ancestors().skip(1).take(2);
    let folder = above
        .find(|folder| folder.ends_with(FOLDER))
        .unwrap_or(named);
    folder.parent().unwrap_or(folder)
}

/// The file that describes a container when the user names it or its project.
fn description(files: &Files, named: &Path) -> Result<PathBuf, String> {
    if files.is_file(named) {
        return Ok(named.to_owned());
    }
    let mut found = in_folder(files, named);
    let folder = named.display();
    match found.len() {
        0 => Err(format!("{folder} has no file {FOLDER}/{FILE}")),
        1 => Ok(found.remove(0)),
        _ => {
            let found = found.iter().map(|file| file.display().to_string());
            let found = found.collect::<Vec<_>>().join("\n");
            Err(format!(
                "{folder} describes several containers. Name one of these files:\n{found}"
            ))
        }
    }
}

/// A container that was made for a project.
#[derive(Clone, Debug)]
pub(crate) struct Made {
    /// The program that runs it.
    pub engine: String,
    pub id: String,
    /// Who works there, and in which folder.
    pub user: Option<String>,
    pub folder: Option<PathBuf>,
}

/// What the program prints at its end.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct End {
    outcome: String,
    container_id: Option<String>,
    remote_user: Option<String>,
    remote_workspace_folder: Option<PathBuf>,
    description: Option<String>,
    message: Option<String>,
}

impl End {
    /// What went wrong, in short. The message is often a long command, and the program has
    /// printed it.
    fn problem(self) -> String {
        let mut said = self.description.or(self.message).unwrap_or_default();
        if let Some((end, _)) = said.char_indices().nth(MAX_PROBLEM) {
            said.truncate(end);
            said.push('…');
        }
        format!("{said}\nOutput shows more.")
            .trim_start()
            .to_owned()
    }
}

/// Starts the container for `named`, a project or the file that describes its container,
/// and makes it first if there is none. `print` gets what is printed meanwhile. The text
/// tells which command of the project failed, if the container is there all the same.
pub(crate) fn up(
    place: &Place,
    named: &Path,
    over: &Cancellation,
    mut print: impl FnMut(Vec<OutputLine>),
) -> Result<(Made, Option<String>), Unreached> {
    let description = description(place.files(), named).map_err(Unreached::Unfit)?;
    let program = program(place).ok_or_else(|| Unreached::Unfit(MISSING.into()))?;
    let engine = engine(place, over).map_err(Unreached::Unfit)?;
    let podman = listening_podman(place, engine, over);
    let folder = project_of(&description);
    let text = |path: &Path| path.display().to_string();
    let mut spec = ProcessSpec::new(text(&program), folder).args([
        "up",
        "--docker-path",
        podman.as_ref().map_or(engine, |(path, _)| path),
        "--workspace-folder",
        &text(folder),
        "--config",
        &text(&description),
    ]);
    spec.args.extend(mount_for_git(place.files(), folder));
    let mut end = None;
    let mut lines = Vec::new();
    let mut in_trace = false;
    let outcome = task::follow(place, &spec, MAX_LINE, |line| {
        match line {
            Some(line) if line.stream == Stream::Stdout => {
                end = serde_json::from_str::<End>(&line.text).ok().or(end.take());
            }
            Some(line) => {
                in_trace = is_trace(&line.text, in_trace);
                if !in_trace {
                    lines.push(without_time(line.clone()));
                }
            }
            None => {}
        }
        if !lines.is_empty() && (line.is_none() || lines.len() == MAX_LINES) {
            print(std::mem::take(&mut lines));
        }
        !over.is_cancelled()
    })
    .map_err(Unreached::Unfit)?;
    if !lines.is_empty() {
        print(lines);
    }
    let end = end.ok_or_else(|| {
        Unreached::Unfit(format!("`{PROGRAM}` ended without a result: {outcome:?}"))
    })?;
    let Some(id) = end.container_id.clone() else {
        return Err(Unreached::Unfit(end.problem()));
    };
    let made = Made {
        engine: engine.into(),
        id,
        user: end.remote_user.clone(),
        folder: end.remote_workspace_folder.clone(),
    };
    let problem = (end.outcome != "success").then(|| end.problem());
    Ok((made, problem))
}

/// Returns its path and the folder that it is in. Nothing if the engine is Docker, or if the
/// system starts no programs there.
fn listening_podman(
    place: &Place,
    engine: &str,
    over: &Cancellation,
) -> Option<(String, TemporaryFolder)> {
    let files = place.files();
    let folder = TemporaryFolder::new(files, &env::temp_dir(), "retrowork-podman-").ok()?;
    let path = folder.path().join(engine);
    files.write(&path, LISTENING_PODMAN.as_bytes()).ok()?;
    files.set_mode(&path, 0o700).ok()?;
    let program = path.display().to_string();
    let engine = Engine {
        place,
        program: &program,
        over,
    };
    let said = engine.run(&["--version"], TELL_LIMIT).ok()?;
    said.starts_with("podman").then_some((program, folder))
}

/// The word that gives the container of a linked worktree the data of Git too. They are in
/// its repository, two levels above the folder that the file `.git` names.
fn mount_for_git(files: &Files, project: &Path) -> Option<String> {
    let root = repository(files, project)?;
    let named = files.read_to_string(&root.join(".git")).ok()?;
    let named = Path::new(named.strip_prefix("gitdir: ")?.trim_end());
    let folder = root.join(named);
    let folder = folder.ancestors().nth(2)?;
    if !files.is_dir(folder) {
        return None;
    }
    if named.is_relative() {
        return Some("--mount-git-worktree-common-dir".into());
    }
    // Git looks for them at the same path there.
    let folder = folder.display().to_string();
    let can_be_told = !folder.contains(',');
    can_be_told.then(|| format!("--mount=type=bind,source={folder},target={folder}"))
}

/// Whether the program tells where in its own code it has failed. Behind all of these
/// lines, the user would not see the reason. Programs of the project have places of their
/// own, which do not follow such a line.
fn is_trace(text: &str, follows_another: bool) -> bool {
    text.starts_with("    at ") && (follows_another || text.contains("devContainersSpecCLI.js:"))
}

/// What the program tells begins with a time, such as `[2026-12-28T17:25:03.141Z] `. It
/// would take much of the line and say little.
fn without_time(mut line: OutputLine) -> OutputLine {
    const LENGTH: usize = 27;
    if line.text.starts_with('[') && line.text.get(LENGTH - 3..LENGTH) == Some("Z] ") {
        line.text.drain(..LENGTH);
        for (part, _) in &mut line.styles {
            *part = part.start.saturating_sub(LENGTH)..part.end.saturating_sub(LENGTH);
        }
    }
    line
}

/// Deletes the container that was made for a project or for the file that describes it.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct DeleteContainer(pub PathBuf);

impl Question for DeleteContainer {
    const NAME: &'static str = "delete a container";
    type Answer = ();

    fn answer(self, place: &Place) {
        // The next window wants another one, and says itself why it cannot make one.
        let _ = delete(place, &self.0);
    }

    fn lost(_: Lost) {}
}

/// This finds also one that has not started well.
fn delete(place: &Place, named: &Path) -> Result<(), String> {
    let description = description(place.files(), named)?;
    let over = &Cancellation::default();
    let program = engine(place, over)?;
    let engine = Engine {
        place,
        program,
        over,
    };
    let folder = project_of(&description);
    engine.delete(&[(LOCAL_FOLDER, folder), (DESCRIPTION, &description)])
}

/// Tells Git in a container who the user is, if nobody did. The project can seem to belong
/// to somebody else there, which Git refuses. Worktrees of the user's own computer seem to
/// be gone there, and Git would clean up after them some day. The arguments are the name
/// and the address of the user, and the repository if Git accepts it on that computer.
const INTRODUCE: &str = r#"
export LC_ALL=C
[ -z "$1" ] || git config --get user.name || git config --global user.name "$1"
[ -z "$2" ] || git config --get user.email || git config --global user.email "$2"
[ -z "$3" ] || git rev-parse --git-dir 2>&1 |
sed -n "s/.*dubious ownership.* at '\(.*\)'.*/\1/p" |
while read -r folder; do git config --global --add safe.directory "$folder"; done
[ ! -d "$(git rev-parse --git-common-dir)/worktrees" ] || git config --get gc.worktreePruneExpire ||
git config --global gc.worktreePruneExpire never
"#;

/// Makes Git ready for the user in the container that was made for `named`.
pub(crate) fn introduce_user(engine: &Engine<'_>, way: &Way, named: &Path) {
    let asked: [&[&str]; 3] = [
        &["config", "--get", "user.name"],
        &["config", "--get", "user.email"],
        &["rev-parse", "--git-dir"],
    ];
    let [name, address, repository] = asked.map(|words| {
        let asked = ProcessSpec::new("git", project_of(named)).args(words.iter().copied());
        let told = task::capture(engine.place, &asked, MAX_LINE, GIT_LIMIT);
        told.map_or_else(|_| String::new(), |told| told.stdout.trim().to_owned())
    });
    let words = way.args.iter().map(String::as_str);
    let script = [
        "/bin/sh",
        "-c",
        INTRODUCE,
        "sh",
        &name,
        &address,
        &repository,
    ];
    // Without Git there, nobody misses this.
    let _ = engine.run(&words.chain(script).collect::<Vec<_>>(), GIT_LIMIT);
}

fn program(place: &Place) -> Option<PathBuf> {
    let path = env::var_os("PATH").unwrap_or_default();
    let installed = env::home_dir().map(|home| home.join(INSTALLED));
    let folders = env::split_paths(&path).chain(installed);
    programs::find(place, PROGRAM, &env::join_paths(folders).ok()?)
}

/// The first program for containers that works here.
fn engine(place: &Place, over: &Cancellation) -> Result<&'static str, String> {
    let path = env::var_os("PATH").unwrap_or_default();
    let installed = (["docker", "podman"].into_iter())
        .filter(|program| programs::find(place, program, &path).is_some());
    let mut problem = "Neither Docker nor Podman is installed on this computer".to_owned();
    for program in installed {
        let engine = Engine {
            place,
            program,
            over,
        };
        match engine.answers() {
            Ok(()) => return Ok(program),
            Err(reason) => problem = reason,
        }
    }
    Err(problem)
}

#[cfg(test)]
mod tests {
    use std::{fs, sync::Arc};

    use retrowork_host::{files::Memory, work::Works};

    use super::*;

    fn files(paths: &[&str]) -> Files {
        let memory: Files = Arc::new(Memory::default());
        for path in paths.iter().map(Path::new) {
            memory.create_dir_all(path.parent().unwrap()).unwrap();
            memory.write(path, b"{}").unwrap();
        }
        memory
    }

    #[test]
    fn a_project_finds_its_descriptions_in_the_repository() {
        let files = files(&[
            "/work/.devcontainer.json",
            "/work/app/.git",
            "/work/app/.devcontainer/devcontainer.json",
            "/work/app/.devcontainer/rust/devcontainer.json",
            "/work/app/.devcontainer/go/devcontainer.json",
            "/work/app/.devcontainer/notes/readme",
            "/work/app/crates/one/Cargo.toml",
            "/work/other/.devcontainer.json",
            "/work/none/Cargo.toml",
            "/work/bare/.git",
        ]);
        let found = |root: &str| descriptions(&files, Path::new(root));
        let app = ["", "go/", "rust/"]
            .map(|name| PathBuf::from(format!("/work/app/.devcontainer/{name}devcontainer.json")));
        assert_eq!(found("/work/app"), app);
        assert_eq!(found("/work/app/crates/one"), app);
        let other = PathBuf::from("/work/other/.devcontainer.json");
        assert_eq!(found("/work/other"), [other]);
        // What is above them belongs to something else.
        assert!(found("/work/none").is_empty() && found("/work/bare").is_empty());
    }

    #[test]
    fn a_container_for_a_worktree_gets_the_data_of_git_too() {
        let files = files(&[
            "/main/.git/worktrees/one/HEAD",
            "/a,b/.git/worktrees/three/HEAD",
            "/none/file",
        ]);
        let mount = "--mount=type=bind,source=/main/.git,target=/main/.git";
        for (folder, data, expected) in [
            ("/one", "/main/.git/worktrees/one", Some(mount)),
            (
                "/two",
                "../main/.git/worktrees/two",
                Some("--mount-git-worktree-common-dir"),
            ),
            // The program that makes the container does not take such a path.
            ("/three", "/a,b/.git/worktrees/three", None),
            ("/four", "/gone/.git/worktrees/four", None),
        ] {
            let crates = Path::new(folder).join("crates/app");
            files.create_dir_all(&crates).unwrap();
            let named = format!("gitdir: {data}\n");
            let file = Path::new(folder).join(".git");
            files.write(&file, named.as_bytes()).unwrap();
            for project in [Path::new(folder), &crates] {
                assert_eq!(mount_for_git(&files, project).as_deref(), expected);
            }
        }
        for project in ["/main", "/none"] {
            assert_eq!(mount_for_git(&files, Path::new(project)), None);
        }
    }

    #[test]
    fn a_description_belongs_to_the_folder_around_it() {
        for (named, project) in [
            ("/work/app/.devcontainer/devcontainer.json", "/work/app"),
            ("/work/app/.devcontainer/go/devcontainer.json", "/work/app"),
            ("/work/app/.devcontainer.json", "/work/app"),
            ("/work/app", "/work/app"),
        ] {
            assert_eq!(project_of(Path::new(named)), Path::new(project), "{named}");
        }
    }

    #[test]
    fn git_there_learns_who_the_user_is_and_that_the_project_is_theirs() {
        let folder = tempfile::tempdir().unwrap();
        let [here, there] = ["here", "there"].map(|name| {
            let folder = folder.path().join(name);
            fs::create_dir(&folder).unwrap();
            folder
        });
        // Leads to another folder, where all seems to belong to others, and to other settings.
        let settings = folder.path().join("settings");
        let args = [
            format!("--chdir={}", there.display()),
            format!("GIT_CONFIG_GLOBAL={}", settings.display()),
            "GIT_CONFIG_NOSYSTEM=1".into(),
            "GIT_TEST_ASSUME_DIFFERENT_OWNER=1".into(),
        ];
        let way = Way {
            program: "env".into(),
            args: args.into(),
            takes_text: false,
        };
        let place = Place::this_computer(Works::default());
        let engine = Engine {
            place: &place,
            program: &way.program,
            over: &Cancellation::default(),
        };
        let git_there = |words: &[&str]| {
            let way = way.args.iter().map(String::as_str);
            let words: Vec<_> = way.chain(["git"]).chain(words.iter().copied()).collect();
            let said = engine.run(&words, GIT_LIMIT);
            said.map(|said| said.trim().to_owned())
        };
        let git_here = |words: &[&str]| {
            let spec = ProcessSpec::new("git", &here).args(words.iter().copied());
            task::capture(&place, &spec, MAX_LINE, GIT_LIMIT).unwrap()
        };
        git_there(&["init"]).unwrap();
        assert!(git_there(&["status"]).is_err());

        // Without a repository here, nobody has said that the one there can be trusted.
        introduce_user(&engine, &way, &here);
        assert!(git_there(&["status"]).is_err());
        // It can have the name of whoever runs this test now.
        let _ = fs::remove_file(&settings);

        git_here(&["init"]);
        git_here(&["config", "user.name", "A User"]);
        git_here(&["config", "user.email", "user@example.org"]);
        git_there(&["config", "--global", "user.email", "other@example.org"]).unwrap();
        introduce_user(&engine, &way, &here);
        git_there(&["status"]).unwrap();
        assert_eq!(git_there(&["config", "user.name"]).unwrap(), "A User");
        // What it knows there stays.
        let address = git_there(&["config", "user.email"]).unwrap();
        assert_eq!(address, "other@example.org");

        // The container does not have the folders of the other worktrees.
        let expires = || git_there(&["config", "gc.worktreePruneExpire"]);
        assert!(expires().is_err());
        git_there(&["commit", "--allow-empty", "-m", "Begin"]).unwrap();
        git_there(&["worktree", "add", "../other"]).unwrap();
        introduce_user(&engine, &way, &here);
        assert_eq!(expires().unwrap(), "never");
    }

    #[test]
    fn a_problem_is_told_once_and_in_short() {
        let end = |description: Option<&str>, message: &str| {
            let end = serde_json::json!({
                "outcome": "error", "description": description, "message": message,
            });
            serde_json::from_value::<End>(end).unwrap().problem()
        };
        let described = end(Some("It failed."), "Command failed: a long one");
        assert_eq!(described, "It failed.\nOutput shows more.");
        let long = end(None, &"é".repeat(400));
        let expected = format!("{}…\nOutput shows more.", "é".repeat(300));
        assert_eq!(long, expected);
    }

    #[test]
    fn only_places_in_the_program_itself_are_left_out() {
        let printed = [
            "Error: Command failed: podman build",
            "    at LU (/cli/dist/spec-node/devContainersSpecCLI.js:488:2312)",
            "    at process.processTicksAndRejections (node:internal/process/task_queues:103:5)",
            "    at async Promise.allSettled (index 0)",
            "Error of the project",
            "    at Object.<anonymous> (/work/app/install.js:1:7)",
            "    at Module._compile (node:internal/modules/cjs/loader:1554:14)",
        ];
        let mut in_trace = false;
        let left_out = printed.map(|line| {
            in_trace = is_trace(line, in_trace);
            in_trace
        });
        assert_eq!(left_out, [false, true, true, true, false, false, false]);
    }

    #[test]
    fn a_project_that_does_not_say_which_container_it_wants_is_refused() {
        let files = files(&[
            "/one/.devcontainer.json",
            "/two/.devcontainer/a/devcontainer.json",
            "/two/.devcontainer/b/devcontainer.json",
            "/none/file",
        ]);
        let found = |named: &str| description(&files, Path::new(named));
        let one = PathBuf::from("/one/.devcontainer.json");
        assert_eq!(found("/one"), Ok(one.clone()));
        assert_eq!(found("/one/.devcontainer.json"), Ok(one));
        let several = found("/two").unwrap_err();
        assert!(several.ends_with(
            "\n/two/.devcontainer/a/devcontainer.json\n/two/.devcontainer/b/devcontainer.json"
        ));
        let missing = "/none has no file .devcontainer/devcontainer.json";
        assert_eq!(found("/none").unwrap_err(), missing);
    }
}
