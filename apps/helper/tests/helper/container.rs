//! Windows whose projects are in containers of `podman`.
//!
//! Each test runs once more in namespaces of its own, where `podman` has nothing to do with
//! the containers of the user and all that was started ends with the test. The containers
//! have programs of this computer, so nothing is fetched.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};

use retrowork_demo::{Options, build_platform_on};
use retrowork_platform::{
    Platform, ViewContent, ViewEvent, ViewId, ViewLocation, ViewTarget, test_support::write_script,
};
use retrowork_projects::{COMMAND_OPEN, ProjectWorkspace};
use retrowork_remote::{RemoteModule, Target};
use serde_json::json;

use super::{
    computer::Computer,
    until,
    window::{Window, label, status},
};

/// Has the folder of a test that runs apart.
const APART: &str = "RETROWORK_TEST_APART";

/// What a container needs for the helper, to do nothing, and to ask for SSH keys.
const PROGRAMS: [&str; 13] = [
    "bash", "cat", "chmod", "head", "id", "mkdir", "mv", "rm", "sh", "sleep", "ssh-add", "uname",
    "wc",
];

/// Lists the SSH keys that the programs of a window can use in a container.
const LIST_KEYS: &str = r#"
for process in /proc/[0-9]*/environ; do
    while IFS= read -r -d "" variable; do
        case $variable in
            SSH_AUTH_SOCK=*.agent) export "$variable"; exec ssh-add -L;;
        esac
    done < "$process"
done
"#;

/// Lets a container do nothing until it is stopped. It goes on while the project has the
/// file `busy`.
const IDLE: &str = "trap 'while [ -e /work/app/busy ]; do sleep 0.1; done; exit 0' TERM
while :; do sleep 0.1; done";

/// Runs the test of this name again where only it has containers. Returns their folder in
/// that run, and nothing once it has ended well.
fn apart(test: &str) -> Option<Containers> {
    if let Some(folder) = env::var_os(APART) {
        let folder = PathBuf::from(folder);
        return Some(Containers { folder });
    }
    let folder = tempfile::tempdir().unwrap();
    let programs = folder.path().join("bin");
    for folder in [&programs, &folder.path().join("user")] {
        fs::create_dir(folder).unwrap();
    }
    // It takes long to begin to listen, as it can after a start of the computer.
    let podman = format!(
        "[ \"$1\" != events ] || sleep 1\n\
         HOME='{0}/user' exec {1} --root '{0}/store' --runroot /run/containers \
         --cgroup-manager=cgroupfs --events-backend=file \"$@\"",
        folder.path().display(),
        found("podman").display(),
    );
    write_script(&programs.join("podman"), &podman);
    write_script(
        &programs.join("docker"),
        "echo 'it does not run' >&2; exit 1",
    );

    let mut path = vec![programs];
    path.extend(env::split_paths(&env::var_os("PATH").unwrap()));
    let ended = Command::new("unshare")
        .args(["--user", "--map-root-user", "--mount", "--pid", "--fork"])
        .args(["--kill-child", "--mount-proc", "sh", "-c"])
        .args(["mount -t tmpfs private /run && exec \"$@\"", "sh"])
        .arg(env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture"])
        .env(APART, folder.path())
        .env("SSH_AUTH_SOCK", folder.path().join("agent"))
        .env("PATH", env::join_paths(path).unwrap())
        .env_remove("XDG_RUNTIME_DIR")
        .status();
    assert!(ended.unwrap().success());
    None
}

/// Where this computer has a program.
fn found(program: &str) -> PathBuf {
    let path = env::var_os("PATH").unwrap();
    let mut files = env::split_paths(&path).map(|folder| folder.join(program));
    files.find(|file| file.is_file()).expect(program)
}

struct Containers {
    folder: PathBuf,
}

impl Containers {
    /// Creates the project `app` here, and what a container for it is made of. The words
    /// make such a container, which gets `metadata`.
    fn prepare(&self, helper: &Path, metadata: &str) -> Vec<String> {
        let app = self.folder.join("app");
        fs::create_dir_all(app.join("src")).unwrap();
        fs::write(app.join("notes.txt"), "first\n").unwrap();
        let root = self.folder.join("root");
        for name in [
            "bin", "dev", "etc", "proc", "run", "sys", "tmp", "work/app", "home/dev",
        ] {
            fs::create_dir_all(root.join(name)).unwrap();
        }
        fs::write(root.join("etc/passwd"), "dev:x:0:0::/home/dev:/bin/bash\n").unwrap();
        for name in PROGRAMS {
            let program = found(name);
            fs::copy(&program, root.join("bin").join(name)).unwrap();
            copy_libraries(&program, &root);
        }
        // Without these, a helper that was not made for other computers does not start.
        copy_libraries(helper, &root);
        [
            "create",
            "--cgroups=disabled",
            "--network=none",
            "--security-opt=label=disable",
            "--mount=type=devpts,destination=/dev/pts",
            "--env=PATH=/bin",
            "--label=com.docker.compose.project=greeter",
            &format!("--label=devcontainer.metadata={metadata}"),
            &format!("--label=devcontainer.local_folder={}", app.display()),
            &format!(
                "--label=devcontainer.config_file={}/.devcontainer.json",
                app.display()
            ),
            &format!("--volume={}:/work/app", app.display()),
            "--name=app",
            "--rootfs",
            &root.display().to_string(),
            "/bin/sh",
            "-c",
            IDLE,
        ]
        .map(Into::into)
        .into()
    }

    /// Returns what podman prints.
    fn podman<I: AsRef<str>>(&self, words: &[I]) -> String {
        let words = words.iter().map(AsRef::as_ref);
        let ended = Command::new(self.folder.join("bin/podman"))
            .args(words)
            .output();
        let ended = ended.unwrap();
        assert!(ended.status.success(), "{ended:?}");
        String::from_utf8(ended.stdout).unwrap().trim().to_owned()
    }

    fn state(&self) -> String {
        self.podman(&["container", "inspect", "--format={{.State.Status}}", "app"])
    }
}

/// Copies what a program is linked with to where the program looks for it.
fn copy_libraries(program: &Path, root: &Path) {
    let listed = Command::new("ldd").arg(program).output().unwrap();
    let listed = String::from_utf8(listed.stdout).unwrap();
    for library in listed
        .split_whitespace()
        .filter(|word| word.starts_with('/'))
    {
        let copy = root.join(&library[1..]);
        if !copy.exists() {
            fs::create_dir_all(copy.parent().unwrap()).unwrap();
            fs::copy(library, copy).unwrap();
        }
    }
}

fn run(words: &[&str]) {
    let ended = Command::new(words[0]).args(&words[1..]).output().unwrap();
    assert!(ended.status.success(), "{ended:?}");
}

const HELPER: &str = env!("CARGO_BIN_EXE_retrowork-helper");

fn window(name: &str, computer: Computer) -> Window {
    let target = Target::named(name).unwrap();
    Window::at(name, target, computer, &["."])
}

fn has_opened(platform: &Platform) -> bool {
    let workspace = platform.services().get::<ProjectWorkspace>().unwrap();
    workspace.project().is_some_and(|open| open.name == "app")
}

#[test]
fn a_window_works_in_a_container_and_ends_with_it() {
    let Some(containers) = apart("container::a_window_works_in_a_container_and_ends_with_it")
    else {
        return;
    };
    let metadata = r#"[{"remoteUser":"dev","remoteEnv":{"TOOLS":"${containerEnv:PATH}:/tools"}}]"#;
    containers.podman(&containers.prepare(Path::new(HELPER), metadata));
    assert_eq!(containers.state(), "created");

    let mut window = window("podman:app", super::computer());
    window.settle("the project opens", has_opened);
    assert_eq!(window.label().text, "podman:app");
    let there = window.platform.shell().computer().clone();
    assert_eq!(there.home, Some(Path::new("/home/dev").into()));
    assert_eq!(there.folder, Some(Path::new("/work/app").into()));

    let notes = Path::new("/work/app/notes.txt");
    retrowork_editor::open_source_file(window.platform.shell_mut(), notes);
    window.settle("the file opens", |platform| {
        let active = platform.shell().active_document();
        active.is_some_and(|document| document.title.contains("notes.txt"))
    });

    containers.podman(&["stop", "app"]);
    window.settle("it says so", |platform| {
        label(platform).text == "podman:app ended"
    });
    let question = window.platform.shell_mut().take_confirmation().unwrap();
    let question = question.question();
    assert_eq!(question.title, "RetroWork has to begin again on podman:app");
    assert!(
        (question.detail).starts_with("It cannot go on there: the container has stopped. "),
        "{}",
        question.detail
    );
    let (_, computer) = window.close();
    // Only the user starts it again.
    assert_eq!(containers.state(), "exited");
    let mut window = self::window("podman:app", computer);
    window.settle("the project opens again", has_opened);
    let (ended, _computer) = window.close();
    assert_eq!(ended, Ok(()));
    assert_eq!(containers.state(), "running");
}

#[test]
fn a_project_opens_in_the_container_that_it_describes() {
    let Some(containers) = apart("container::a_project_opens_in_the_container_that_it_describes")
    else {
        return;
    };
    let folder = &containers.folder.canonicalize().unwrap();
    // The project is a linked worktree, so Git has its data in another folder.
    let [main, app] = ["main", "app"].map(|name| folder.join(name).display().to_string());
    let author = [
        "-c",
        "user.name=A Tester",
        "-c",
        "user.email=tester@example.org",
    ];
    let commit = ["commit", "--allow-empty", "--message=Begin"];
    run(&["git", "init", &main]);
    run(&[&["git", "-C", &main][..], &author, &commit].concat());
    run(&["git", "-C", &main, "worktree", "add", "-b", "topic", &app]);

    let metadata = r#"{"remoteUser":"dev","forwardPorts":[41234,"db:5432"]}"#;
    let words = containers.prepare(Path::new(HELPER), metadata);
    // A database, for example, that the same file for Compose describes.
    let beside = words.iter().filter(|word| !word.contains("devcontainer."));
    let beside: Vec<_> = beside.map(|word| word.replace("=app", "=beside")).collect();
    let quoted = |words: &[String]| shlex::try_join(words.iter().map(String::as_str)).unwrap();
    let description = folder.join("app/.devcontainer.json");
    fs::write(&description, "{}").unwrap();
    // Stands for the program that reads the description, and waits for the container as it does.
    let program = format!(
        "podman=$3\n\
         echo \"$*\" | sed \"s:$podman:${{podman##*/}}:\" >> '{0}/asked'\n\
         podman ps --all --format '{{{{.State}}}}' > '{0}/states'\n\
         echo '[2026-12-28T17:25:03.141Z] Making a container' >&2\n\
         if [ -e '{0}/fails' ]; then\n\
             echo '    at SU (/cli/devContainersSpecCLI.js:432:4807)' >&2\n\
             echo '{{\"outcome\":\"error\",\"message\":\"no space\",\"description\":\"It failed.\"}}'\n\
             exit 1\n\
         fi\n\
         for mount; do :; done\n\
         podman container exists app || podman create \"$mount\" {1} > /dev/null\n\
         podman container exists beside || podman create {2} > /dev/null\n\
         \"$podman\" events --format json --filter event=start > '{0}/events' &\n\
         podman start app beside > /dev/null\n\
         until grep -q '\"Name\":\"app\"' '{0}/events'; do sleep 0.1; done\n\
         kill $!\n\
         id=$(podman container inspect --format '{{{{.Id}}}}' app)\n\
         echo \"{{\\\"outcome\\\":\\\"success\\\",\\\"containerId\\\":\\\"$id\\\"}}\"",
        folder.display(),
        quoted(&words[1..]),
        quoted(&beside[1..]),
    );
    write_script(&folder.join("bin/devcontainer"), &program);
    fs::write(folder.join("fails"), "").unwrap();

    let name = format!("devcontainer:{}", folder.join("app").display());
    let mut window = window(&name, super::computer());
    window.settle("it says why it failed", |platform| {
        label(platform).text == "app (container) no connection"
    });
    assert_eq!(
        window.label().detail.as_deref(),
        Some("It failed.\nOutput shows more.")
    );
    let printed = |window: &Window, text: &str| {
        let lines = window.platform.shell().output().lines();
        lines.iter().any(|line| line.text == text)
    };
    assert!(printed(&window, "Making a container"));
    let lines = window.platform.shell().output().lines();
    assert!(lines.iter().all(|line| !line.text.contains("CLI.js")));
    let asked = fs::read_to_string(folder.join("asked")).unwrap();
    let expected = format!(
        "up --docker-path podman --workspace-folder {app} --config {} \
         --mount=type=bind,source={main}/.git,target={main}/.git\n",
        description.display()
    );
    assert_eq!(asked, expected);

    let key = folder.join("key").display().to_string();
    let agent = folder.join("agent").display().to_string();
    let make = ["ssh-keygen", "-t", "ed25519", "-N", "", "-C", "a test key"];
    run(&[&make[..], &["-f", &key]].concat());
    run(&["ssh-agent", "-a", &agent]);
    run(&["ssh-add", "-q", &key]);
    fs::remove_file(folder.join("fails")).unwrap();
    let question = window.platform.shell_mut().take_confirmation().unwrap();
    window.platform.answer_confirmation(&question, true);
    window.settle("the project opens", has_opened);
    window.settle("Git knows the worktree there", |platform| {
        status(platform, "status.git").is_some_and(|label| label.text == "Git: topic")
    });
    window.settle("its ports are here", |platform| {
        let lines = platform.shell().output().lines();
        let told = |port: &str| {
            let begin = format!("Port {port} of app (container) is localhost:");
            lines.iter().any(|line| line.text.starts_with(&begin))
        };
        told("41234") && told("db:5432")
    });

    // The keys stay here, and programs there can use them.
    let keys = containers.podman(&["exec", "app", "bash", "-c", LIST_KEYS]);
    assert!(keys.ends_with(" a test key"), "{keys}");

    // Both containers are there for this window. The next one waits until they have stopped.
    let busy = folder.join("app/busy");
    fs::write(&busy, "").unwrap();
    fs::write(folder.join("fails"), "").unwrap();
    let (ended, computer) = window.close();
    assert_eq!(ended, Ok(()));
    let mut window = self::window(&name, computer);
    until("they stop", || containers.state() == "stopping");
    thread::sleep(Duration::from_millis(300));
    fs::remove_file(busy).unwrap();
    window.settle("it says why it failed", |platform| {
        label(platform).text == "app (container) no connection"
    });
    let states = fs::read_to_string(folder.join("states")).unwrap();
    assert_eq!(states, "exited\nexited\n");
    let waited = "Waiting until the containers of the last window have stopped";
    assert!(printed(&window, waited));

    // Also one that does not start any more is made again.
    let made = containers.podman(&["container", "inspect", "--format={{.Id}}", "app"]);
    build_again(&mut window);
    let (ended, computer) = window.close();
    assert_eq!(ended, Ok(()));
    fs::remove_file(folder.join("fails")).unwrap();
    let mut window = self::window(&name, computer);
    window.settle("the project opens in another one", has_opened);
    let other = containers.podman(&["container", "inspect", "--format={{.Id}}", "app"]);
    assert_ne!(other, made);

    // And one that has stopped, in which nothing works any more.
    containers.podman(&["stop", "app"]);
    window.settle("it says so", |platform| {
        label(platform).text == "app (container) ended"
    });
    build_again(&mut window);
    let _ = window.close();
    let left = containers.podman(&["ps", "--all", "--format={{.Names}}"]);
    assert_eq!(left, "beside");
}

#[test]
fn a_project_that_does_not_open_here_can_do_so_in_its_container() {
    let test = "container::a_project_that_does_not_open_here_can_do_so_in_its_container";
    let Some(containers) = apart(test) else {
        return;
    };
    let app = containers.folder.canonicalize().unwrap().join("app");
    fs::create_dir_all(app.join(".retrowork")).unwrap();
    fs::write(app.join(".retrowork/project.toml"), "?").unwrap();
    fs::write(app.join(".devcontainer.json"), "{}").unwrap();
    // Stands for the program that opens the other window.
    let [program, words] = ["window", "words"].map(|name| containers.folder.join(name));
    write_script(&program, &format!("echo \"$*\" > '{}'", words.display()));
    let remote = RemoteModule {
        program,
        words: vec!["--no-restore".into()],
        ..RemoteModule::default()
    };
    let mut window = Window {
        platform: build_platform_on(&Options::default(), remote),
        computer: super::computer(),
    };

    window.execute(COMMAND_OPEN, Some(json!({ "directory": app })));
    window.next("it does not open", |platform| {
        let workspace = platform.services().get::<ProjectWorkspace>().unwrap();
        (workspace.unopened_folders() == [app.clone()]).then_some(())
    });
    window.execute("remote.open", None);
    let offered = window.next("the list offers its container", |platform| {
        let list = platform.shell().active_view(ViewLocation::Dialog)?;
        let ViewContent::Chooser(list) = platform.view_content(list)? else {
            panic!("a list to choose from");
        };
        (list.rows.iter()).position(|row| row.label == "Container of app")
    });
    let list = ViewTarget::View(ViewId::literal("remote.computers"));
    let chosen = ViewEvent::RowActivate(offered);
    window.platform.view_event(&list, chosen).unwrap();
    let expected = format!("--no-restore --on devcontainer:{} .", app.display());
    until("the other window opens", || {
        fs::read_to_string(&words).is_ok_and(|words| words.trim_end() == expected)
    });
    let (ended, _computer) = window.close();
    assert_eq!(ended, Ok(()));
}

/// Wants another container instead of what the window offers.
fn build_again(window: &mut Window) {
    let offer = window.platform.shell_mut().take_confirmation().unwrap();
    window.platform.answer_confirmation(&offer, false);
    window.execute("remote.build-container", None);
    let question = window.platform.shell_mut().take_confirmation().unwrap();
    assert_eq!(question.question().title, "Build app (container) again?");
    window.platform.answer_confirmation(&question, true);
    assert!(window.platform.shell().restart_requested());
}
