//! A window whose projects are where a helper runs.

use std::{
    env, fs,
    io::{Read as _, Write as _},
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
    path::PathBuf,
    process::Command,
    thread,
    time::{Duration, Instant},
};

use retrowork_demo::{Arrival, Options, build_platform_on};
use retrowork_editor::EditorModule;
use retrowork_host::{errands::Errands, reach::Way, work::Works};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandId, Confirmation, DesktopRequest, Module,
    ModuleManifest, NameRequest, Platform, StatusLabel, ViewContent, ViewId,
};
use retrowork_projects::{COMMAND_OPEN, ProjectWorkspace, ProjectsModule, VIEW_FILES};
use retrowork_remote::{ComingHelpers, Elsewhere, RemoteModule, Target};
use semver::Version;
use serde_json::json;

use super::*;

/// The entry of the status bar about the other computer.
const COMPUTER: &str = "status.computer";

/// A window of the application and the computer that has its projects.
pub struct Window {
    pub computer: Computer,
    pub platform: Platform,
}

/// The program that puts the questions of others. A test is none.
struct ErrandsModule;

impl Module for ErrandsModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.errands", "Errands", Version::new(1, 0, 0))
    }

    fn works(&self, works: &mut Works) {
        works.share(Errands(env!("CARGO_BIN_EXE_retrowork-helper").into()));
    }

    fn activate(&self, _: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        Ok(())
    }
}

impl Window {
    /// The user calls the target `name` and names these words of it. The state of the
    /// window is in the folder of the computer.
    pub fn at(name: &str, target: Target, computer: Computer, words: &[&str]) -> Self {
        let options = Options {
            state_dir: Some(computer.folder.path().join("state")),
            open: (words.iter())
                .map(|word| Arrival::there((*word).to_owned(), None))
                .collect(),
            ..Options::default()
        };
        let remote = remote(name, target, &computer);
        Self {
            platform: build_platform_on(&options, remote),
            computer,
        }
    }

    /// The way there leads through the lines `before` of a shell script. The folder of the
    /// computer is `$0` for them.
    fn new(before: &str) -> Self {
        let computer = computer();
        let target = Target::Always(way(before, &computer));
        Self::at("the other one", target, computer, &[])
    }

    /// It has less than the application, but the way there can ask something.
    fn asking(before: &str) -> Self {
        let computer = computer();
        let target = Target::Always(way(before, &computer));
        let remote = remote("the other one", target, &computer);
        let elsewhere = remote.elsewhere.as_ref().unwrap();
        let platform = Platform::builder().project(elsewhere.name(), elsewhere.route());
        let platform = platform
            .module(ErrandsModule)
            .module(EditorModule)
            .module(ProjectsModule::default())
            .module(retrowork_git::GitModule)
            .module(remote);
        Self {
            platform: platform.build(),
            computer,
        }
    }

    #[track_caller]
    pub fn settle(&mut self, what: &str, is_so: impl Fn(&Platform) -> bool) {
        let end = Instant::now() + LIMIT;
        while !is_so(&self.platform) {
            assert!(Instant::now() < end, "{what}: {}", self.says());
            self.platform.wait(Duration::from_millis(10));
            self.platform.pump();
        }
    }

    /// Goes on until the user has to do something.
    #[track_caller]
    pub fn next<T>(&mut self, what: &str, take: impl Fn(&mut Platform) -> Option<T>) -> T {
        let end = Instant::now() + LIMIT;
        loop {
            if let Some(found) = take(&mut self.platform) {
                return found;
            }
            assert!(Instant::now() < end, "{what}: {}", self.says());
            self.platform.wait(Duration::from_millis(10));
            self.platform.pump();
        }
    }

    /// What a test that waits in vain tells.
    fn says(&self) -> String {
        let label = status(&self.platform, COMPUTER).map(|label| (label.text, label.detail));
        format!("{}, {label:?}", self.platform.shell().status())
    }

    /// The dialog in which a program asks something.
    #[track_caller]
    fn asked(&mut self) -> NameRequest {
        self.next("it asks", |platform| platform.program_question())
    }

    #[track_caller]
    fn confirmation(&mut self) -> Confirmation {
        self.next("it wants to know how to go on", |platform| {
            platform.shell_mut().take_confirmation()
        })
    }

    /// What the status bar says about the other computer.
    pub fn label(&self) -> StatusLabel {
        label(&self.platform)
    }

    pub fn execute(&mut self, command: &'static str, args: Option<serde_json::Value>) {
        let command = CommandId::literal(command);
        self.platform.execute(&command, args.as_ref()).unwrap();
    }

    /// Opens a new project there, and returns its source file.
    fn open_project(&mut self) -> PathBuf {
        let project = self.computer.home().join("app");
        let main = project.join("src/main.rs");
        fs::create_dir_all(project.join("src")).unwrap();
        fs::write(
            project.join("Cargo.toml"),
            "[package]\nname = \"app\"\nedition = \"2024\"\n",
        )
        .unwrap();
        fs::write(&main, "fn main() {}\n").unwrap();
        self.execute(COMMAND_OPEN, Some(json!({ "directory": project })));
        self.settle("the project is open", |platform| {
            let workspace = platform.services().get::<ProjectWorkspace>().unwrap();
            workspace.project().is_some_and(|open| open.name == "app")
        });
        main
    }

    /// Kills the program that leads to the other computer.
    fn lose_connection(&self) {
        let ways = fs::read_to_string(self.computer.folder.path().join("ways")).unwrap();
        let last = ways.lines().last().unwrap();
        assert!(
            Command::new("kill")
                .args(["-9", last])
                .status()
                .unwrap()
                .success()
        );
    }

    pub fn close(self) -> (Result<(), String>, Computer) {
        let shutdown = self.platform.begin_shutdown().unwrap();
        let ended = shutdown.shutdown(LIMIT);
        drop(self.platform);
        (ended, self.computer)
    }
}

/// The way to a computer, through the lines `before` of a shell script.
fn way(before: &str, computer: &Computer) -> Way {
    let mut way = computer.way.clone();
    // The user has the same tools there.
    let home = env::home_dir().unwrap();
    for (name, tools) in [("RUSTUP_HOME", ".rustup"), ("CARGO_HOME", ".cargo")] {
        let tools = env::var_os(name).map_or_else(|| home.join(tools), PathBuf::from);
        (way.args).push(format!("{name}={}", tools.display()));
    }
    (way.args).push(format!("PATH={}", env::var("PATH").unwrap()));
    let script = format!("cd \"$0/home\"\necho $$ >> \"$0/ways\"\n{before}\nexec \"$@\"");
    let folder = computer.folder.path().display().to_string();
    let mut args = vec!["-c".to_owned(), script, folder];
    args.push(std::mem::replace(&mut way.program, "sh".into()));
    args.append(&mut way.args);
    way.args = args;
    way
}

/// What leads a window to the target.
fn remote(name: &str, target: Target, computer: &Computer) -> RemoteModule {
    let folder = computer.folder.path();
    let helpers = ComingHelpers {
        folder: folder.join("helpers"),
        version: env!("RETROWORK_SOURCES").into(),
    };
    let record = Some(folder.join("sessions"));
    let elsewhere = Elsewhere::new(target.title(name), target, helpers, record);
    RemoteModule {
        elsewhere: Some(elsewhere.unwrap()),
        ..RemoteModule::default()
    }
}

pub fn label(platform: &Platform) -> StatusLabel {
    status(platform, COMPUTER).expect("the status bar names the other computer")
}

/// What an entry of the status bar says.
pub fn status(platform: &Platform, entry: &str) -> Option<StatusLabel> {
    let shell = platform.shell();
    let mut entries = platform.contributions().status_entries(shell);
    entries.find_map(|(id, label, _)| (id == Some(entry)).then_some(label))
}

fn is_connected(platform: &Platform) -> bool {
    label(platform).text == "the other one"
}

#[test]
fn a_window_works_on_the_other_computer_and_goes_on_after_a_break() {
    let mut window = Window::new("");
    let hint = |platform: &Platform| match platform.view_content(&ViewId::literal(VIEW_FILES)) {
        Some(ViewContent::Tree(files)) => files.empty_hint,
        _ => panic!("a tree of files"),
    };
    assert_eq!(hint(&window.platform), "Waiting for the other one…");
    window.settle("it connects", is_connected);
    let home = window.computer.home();
    // The home folder there is another one than here.
    window.settle("the computer is known", |platform| {
        platform.shell().computer().home.is_some()
    });
    assert_eq!(hint(&window.platform), "Use File > Open Folder to start.");
    assert_eq!(
        window.platform.shell().computer().home.as_deref(),
        Some(&*home)
    );
    let main = window.open_project();
    retrowork_editor::open_source_file(window.platform.shell_mut(), &main);
    window.settle("the file is open", |platform| {
        let document = platform.shell().active_document();
        document.is_some_and(|document| document.provider.session().is_some())
    });
    let session = |window: &Window| {
        let document = window.platform.shell().active_document().unwrap();
        document.provider.session().unwrap()
    };
    let saved = |platform: &Platform| {
        let session = platform
            .shell()
            .active_document()
            .unwrap()
            .provider
            .session();
        !session.unwrap().status().dirty
    };
    session(&window).edit("fn main() { one() }\n".into());
    window.execute("projects.save", None);
    window.settle("the file is saved", saved);
    assert_eq!(fs::read_to_string(&main).unwrap(), "fn main() { one() }\n");

    // The network goes away. What is saved then arrives later.
    let ways = window.computer.folder.path().join("ways");
    let count = || fs::read_to_string(&ways).unwrap().lines().count();
    let before = count();
    window.lose_connection();
    session(&window).edit("fn main() { two() }\n".into());
    window.execute("projects.save", None);
    window.settle("the file is saved", saved);
    assert_eq!(fs::read_to_string(&main).unwrap(), "fn main() { two() }\n");
    assert!(count() > before);
    window.settle("the window says so", is_connected);

    let (ended, computer) = window.close();
    assert_eq!(ended, Ok(()));
    assert!(!computer.folder.path().join("sessions").exists());
}

/// What runs there goes on without the window, so it waits for nothing and has nothing to
/// report.
#[test]
fn a_window_closes_at_once_without_a_connection() {
    let mut window =
        Window::new("[ ! -e \"$0/away\" ] || { echo 'no route to it' >&2; exit 255; }");
    window.settle("it connects", is_connected);
    window.open_project();
    fs::write(window.computer.folder.path().join("away"), "").unwrap();
    window.lose_connection();
    let ways = window.computer.folder.path().join("ways");
    let count = || fs::read_to_string(&ways).unwrap().lines().count();
    let before = count();
    window.settle("it has tried again", |platform| {
        count() > before + 1 && label(platform).text == "the other one no connection"
    });
    // The user reads the same reason once.
    let output = window.platform.shell().output().lines();
    let told = output
        .iter()
        .filter(|line| line.text.ends_with(": no route to it"));
    assert_eq!(told.count(), 1);
    let begun = Instant::now();
    let (ended, _computer) = window.close();
    assert_eq!(ended, Ok(()));
    let took = begun.elapsed();
    assert!(took < Duration::from_secs(5), "{took:?}");
}

#[test]
fn a_window_that_cannot_reach_its_computer_says_why_and_closes() {
    let mut window = Window::new("echo 'no route to it' >&2; exit 255");
    window.settle("it gives up for now", |platform| {
        label(platform).text == "the other one no connection"
    });
    assert_eq!(window.label().detail.as_deref(), Some("no route to it"));
    let question = window.confirmation();
    assert_eq!(
        question.question().title,
        "RetroWork cannot reach the other one"
    );
    let ways = window.computer.folder.path().join("ways");
    let count = || fs::read_to_string(&ways).unwrap().lines().count();
    assert_eq!(count(), 1);
    window.platform.answer_confirmation(&question, true);
    window.settle("it tries again", |_| count() == 2);
    // The window waits for no answer of a computer that is not there.
    window.close().0.unwrap_or_default();
}

#[test]
fn the_user_answers_what_the_way_there_asks() {
    let mut window = Window::asking(
        "until [ \"$answer\" = sesame ]; do \"$SSH_ASKPASS\" 'password: ' > \"$0/answer\" || exit 5; read -r answer < \"$0/answer\"; done",
    );
    let asked = window.asked();
    assert_eq!(asked.title, "Connect with the other one");
    assert_eq!((&*asked.detail, asked.is_secret), ("password:", true));
    window.platform.refuse_name(asked);
    let question = window.confirmation();
    assert_eq!(question.question().detail, "a question was not answered");
    window.platform.answer_confirmation(&question, true);
    let asked = window.asked();
    assert_eq!(
        (&*asked.detail, asked.problem.as_deref()),
        ("password:", None)
    );
    window.platform.answer_name(asked, "open".into());
    let asked = window.asked();
    assert_eq!(asked.problem.as_deref(), Some("That was not right"));
    window.platform.answer_name(asked, "sesame".into());
    window.settle("it connects", is_connected);

    // The user works now, so only the status bar tells that an answer is needed.
    window.lose_connection();
    window.settle("it asks again", |platform| {
        label(platform).text == "the other one asks something"
    });
    assert!(window.platform.program_question().is_none());
    window.execute("remote.answer", None);
    let asked = window.asked();
    window.platform.answer_name(asked, "wrong".into());
    // Who has begun to answer waits for the next question.
    let asked = window.asked();
    window.platform.answer_name(asked, "sesame".into());
    window.settle("it connects again", is_connected);
    assert_eq!(window.close().0, Ok(()));
}

#[test]
fn a_window_begins_again_when_the_helper_has_ended() {
    let mut window = Window::new("");
    window.settle("it connects", is_connected);
    let folder = window.computer.folder.path().join("tmp");
    let serving = format!("serve {}", folder.display());
    let killed = Command::new("pkill").args(["-9", "-f", &serving]).status();
    assert!(killed.unwrap().success());
    window.settle("it says so", |platform| {
        label(platform).text == "the other one ended"
    });
    let question = window.confirmation();
    assert_eq!(
        question.question().title,
        "RetroWork has to begin again on the other one"
    );
    // The user wants to look at something first.
    window.platform.answer_confirmation(&question, false);
    assert!(!window.platform.shell().restart_requested());
    window.execute("remote.try-now", None);
    let question = window.confirmation();
    window.platform.answer_confirmation(&question, true);
    assert!(window.platform.shell().restart_requested());
    let (ended, computer) = window.close();
    assert_eq!(ended, Ok(()));
    // The next window deletes what is left of the helper.
    let sessions = fs::read_to_string(computer.folder.path().join("sessions")).unwrap();
    assert_eq!(sessions.lines().count(), 1);
}

#[test]
fn a_page_of_a_program_there_opens_here() {
    let mut window = Window::new("");
    window.settle("it connects", is_connected);
    // A program there repeats what it hears.
    let program = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = program.local_addr().unwrap().port();
    thread::spawn(move || {
        for mut stream in program.incoming().flatten() {
            let mut heard = Vec::new();
            stream.read_to_end(&mut heard).unwrap();
            stream.write_all(&heard).unwrap();
        }
    });
    let address = format!("http://127.0.0.1:{port}/page?a=b");
    window.execute("remote.browse", Some(json!({ "address": address })));
    let end = Instant::now() + LIMIT;
    let opened = loop {
        match window.platform.shell_mut().take_desktop_request() {
            Some(DesktopRequest::BrowseHere(address)) => break address,
            other => assert!(other.is_none() && Instant::now() < end, "{other:?}"),
        }
        window.platform.wait(Duration::from_millis(10));
        window.platform.pump();
    };
    // Both computers are the same one in this test, so the port has another number.
    let here = opened.strip_prefix("http://localhost:").unwrap();
    let here: u16 = here.strip_suffix("/page?a=b").unwrap().parse().unwrap();
    assert_ne!(here, port);
    for said in ["hello".to_owned(), "x".repeat(5_000_000)] {
        let mut browser = TcpStream::connect((Ipv4Addr::LOCALHOST, here)).unwrap();
        browser.set_read_timeout(Some(LIMIT)).unwrap();
        browser.write_all(said.as_bytes()).unwrap();
        browser.shutdown(Shutdown::Write).unwrap();
        let mut heard = String::new();
        browser.read_to_string(&mut heard).unwrap();
        assert!(heard == said, "{} bytes", heard.len());
    }

    // An address elsewhere is opened as it is.
    let address = "https://example.org/";
    window.execute("remote.browse", Some(json!({ "address": address })));
    let request = window.platform.shell_mut().take_desktop_request();
    assert_eq!(request, Some(DesktopRequest::BrowseHere(address.into())));
    window.close().0.unwrap();
}
