//! The Terminal module through the platform's public API, with a real shell.

use retrowork_host::{files::Files, work::Works};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use retrowork_editor::EditorModule;
use retrowork_host::task::{Captured, OutputLine, ProcessSpec};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandId, Dependency, DesktopRequest, Module,
    ModuleManifest, NativeValue, Platform, TextPoint, ViewContent, ViewEvent, ViewId, ViewTarget,
};
use retrowork_projects::{
    ActionDefinition, ActionId, BuildConfiguration, COMMAND_OPEN, COMMAND_RERUN_LAST, COMMAND_RUN,
    COMMAND_SELECT_RUN, OutputReader, Project, ProjectProvider, ProjectRegistry, ProjectWorkspace,
    ProjectsModule, Request, STANDARD_ACTIONS, Scope, Target as ProjectTarget, TargetKind, Unit,
    share_provider,
};
use retrowork_terminal::{
    COMMAND_CLEAR, COMMAND_CLOSE, COMMAND_COPY, COMMAND_NEW, COMMAND_OPEN as COMMAND_OPEN_HERE,
    COMMAND_RUN as COMMAND_RUN_HERE, COMMAND_SHOW, Colors, Flags, Place, Rgb, Screen, Scroll,
    Selecting, Target, TerminalEvent, TerminalModel, TerminalModule, VIEW_TERMINAL, WindowSize,
};
use serde_json::json;

/// Asks for a name and fails without one.
const PROGRAM: &str = r#"
printf 'Who? '; read name
echo "$GREETING $name, see notes/one.txt:2"
test -n "$name"
"#;

/// Makes every folder with `greet` a project with the program [`PROGRAM`]. It
/// cannot be built while the file is empty.
struct Greeter;

impl Module for Greeter {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.greeter", "Greeter", semver::Version::new(1, 0, 0))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }

    fn works(&self, works: &mut Works) {
        share_provider(works, Arc::new(Greeter));
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.require_service::<ProjectRegistry>()?
            .register(cx, Arc::new(Greeter))
    }
}

impl ProjectProvider for Greeter {
    fn id(&self) -> &'static str {
        "greeter"
    }

    fn name(&self) -> &'static str {
        "Greeter"
    }

    fn actions(&self) -> &'static [ActionDefinition] {
        STANDARD_ACTIONS
    }

    fn detect(&self, _: &Files, folder: &Path) -> bool {
        folder.join("greet").is_file()
    }

    fn opens_without_configuration(&self) -> bool {
        true
    }

    fn discovery(&self, folder: &Path) -> ProcessSpec {
        ProcessSpec::new("true", folder)
    }

    fn parse_discovery(&self, _: &Files, folder: &Path, _: &Captured) -> Result<Project, String> {
        let target = ProjectTarget {
            id: "greet".into(),
            name: "greet".into(),
            kind: TargetKind::Binary,
            source: Some(folder.join("greet")),
        };
        Ok(Project {
            provider: "greeter".into(),
            name: "hall".into(),
            root: folder.to_owned(),
            units: vec![Unit {
                id: "hall".into(),
                name: "hall".into(),
                version: None,
                manifest: folder.join("greet"),
                targets: vec![target],
                features: Vec::new(),
            }],
            workspace: None,
        })
    }

    fn default_build_configurations(&self, _: &Project) -> Vec<BuildConfiguration> {
        vec![BuildConfiguration {
            name: "Plain".into(),
            environment: BTreeMap::new(),
            settings: serde_json::Map::new(),
        }]
    }

    fn availability(&self, _: &Project, _: &ActionId, _: &Scope) -> Result<(), String> {
        Ok(())
    }

    fn plan(&self, project: &Project, request: &Request<'_>) -> Result<ProcessSpec, String> {
        let script = if request.in_terminal {
            PROGRAM
        } else {
            "test -s greet"
        };
        Ok(ProcessSpec::new("/bin/sh", &project.root).args(["-c", script]))
    }

    fn output_reader<'a>(&'a self, _: &'a Files, _: &'a Project) -> Box<dyn OutputReader + 'a> {
        Box::new(|_: &OutputLine| Vec::new())
    }
}

/// A window with a project whose shells run `shell`.
struct App {
    platform: Platform,
    root: PathBuf,
    _folder: tempfile::TempDir,
}

impl App {
    fn new(shell: &str) -> Self {
        Self::with_files(shell, &[])
    }

    /// The project also has `files`, by path.
    fn with_files(shell: &str, files: &[(&str, &str)]) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap().join("project");
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::write(root.join("notes/one.txt"), "first\nsecond\n").unwrap();
        for (path, text) in files {
            let file = root.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        let settings = folder.path().join("settings.toml");
        fs::write(&settings, format!("[terminal]\nshell = \"{shell}\"\n")).unwrap();
        let mut platform = Platform::builder()
            .user_settings(settings)
            .module(EditorModule)
            .module(ProjectsModule::default())
            .module(Greeter)
            .module(TerminalModule)
            .build();
        assert!(platform.modules().iter().all(|module| module.is_active()));
        let open = CommandId::literal(COMMAND_OPEN);
        (platform.execute(&open, Some(&json!({ "directory": root })))).unwrap();
        let mut app = Self {
            platform,
            root,
            _folder: folder,
        };
        app.until("the project is open", |platform| {
            let projects = platform.services().get::<ProjectWorkspace>().unwrap();
            (projects.project().is_some() && !projects.is_discovering()).then_some(())
        });
        app
    }

    fn until<T>(&mut self, what: &str, find: impl Fn(&Platform) -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.platform.caret_rested();
            if let Some(found) = find(&self.platform) {
                return found;
            }
            if Instant::now() > deadline {
                let screen = model(&self.platform).screen;
                let text = screen.map(|screen| screen.picture().text());
                panic!("no {what} in {text:?}");
            }
            self.platform.wait(Duration::from_millis(20));
            self.platform.pump();
        }
    }

    fn run(&mut self, command: &'static str) {
        self.platform
            .execute(&CommandId::literal(command), None)
            .unwrap();
    }

    /// Runs a command that ends a terminal, once the user has agreed or not. Returns what
    /// was asked.
    fn end(&mut self, command: &'static str, is_agreed: bool) -> String {
        self.run(command);
        let deadline = Instant::now() + Duration::from_secs(20);
        let asked = loop {
            if let Some(asked) = self.platform.shell_mut().take_confirmation() {
                break asked;
            }
            assert!(Instant::now() < deadline, "nothing was asked");
            self.platform.wait(Duration::from_millis(20));
            self.platform.pump();
        };
        self.platform.answer_confirmation(&asked, is_agreed);
        asked.question().detail.clone()
    }

    fn refusal(&self, command: &'static str) -> Option<String> {
        (self.platform).command_disabled_reason(&CommandId::literal(command), None)
    }

    /// The terminal in front, once its shell waits for a command.
    fn shell(&mut self) -> Screen {
        self.until("prompt", |platform| {
            let screen = model(platform).screen?;
            screen.picture().text().ends_with('$').then_some(screen)
        })
    }

    /// Waits until a line of the terminal in front is `line`.
    fn line(&mut self, line: &str) {
        self.until(line, |platform| {
            let text = model(platform).screen?.picture().text();
            text.lines().any(|shown| shown == line).then_some(())
        });
    }

    fn event(&mut self, event: TerminalEvent) {
        let target = ViewTarget::View(ViewId::literal(VIEW_TERMINAL));
        let event = ViewEvent::Native(NativeValue::new(event));
        self.platform.view_event(&target, event).unwrap();
    }

    fn is_shown(&self) -> bool {
        self.platform.shell().is_view_shown(VIEW_TERMINAL)
    }
}

fn model(platform: &Platform) -> TerminalModel {
    let content = platform.view_content(&ViewId::literal(VIEW_TERMINAL));
    let Some(ViewContent::Native(model)) = content else {
        panic!("a native view")
    };
    model.get::<TerminalModel>().unwrap().clone()
}

fn place(row: usize, column: usize) -> Place {
    Place {
        row,
        column,
        right: false,
    }
}

#[test]
fn a_shell_runs_in_the_project_and_its_text_leads_to_files() {
    let mut app = App::new("/bin/sh");
    assert!(!app.is_shown());
    app.run(COMMAND_SHOW);
    let screen = app.shell();
    assert!(app.is_shown());
    assert!(model(&app.platform).wishes.keyboard.get());
    assert_eq!(screen.folder().as_deref(), Some(app.root.as_path()));
    let tabs = model(&app.platform).tabs;
    assert_eq!((tabs.len(), tabs[0].folder.as_str()), (1, "project"));

    // What the program writes can be selected and copied.
    assert!(app.refusal(COMMAND_COPY).is_some());
    screen.input(b"clear; echo $TERM; echo notes/one.txt:2:3\n".into());
    app.line("notes/one.txt:2:3");
    let picture = screen.picture();
    let row = (picture.rows.iter())
        .position(|row| {
            row.first()
                .is_some_and(|part| part.text.starts_with("xterm"))
        })
        .unwrap();
    screen.select(Selecting::Lines, place(row, 0));
    assert_eq!(screen.selected_text().as_deref(), Some("xterm-256color\n"));
    screen.select(Selecting::Simple, place(row, 0));
    screen.select_to(place(row, 5));
    app.run(COMMAND_COPY);
    assert_eq!(
        app.platform.shell_mut().take_desktop_request(),
        Some(DesktopRequest::Copy("xterm".into()))
    );

    let link = app.until("link", |_| screen.links(&screen.picture()).pop());
    assert_eq!(link.name, "notes/one.txt:2:3");
    let file = app.root.join("notes/one.txt");
    assert_eq!(link.target, Target::File(file, TextPoint::new(2, 3)));
    app.event(TerminalEvent::Open(link.target));
    let title = app.until("the file in front", |platform| {
        platform
            .shell()
            .active_document()
            .map(|document| document.title.clone())
    });
    assert_eq!(title, "one.txt");
    app.event(TerminalEvent::Open(Target::Page(
        "https://example.invalid/".into(),
    )));
    assert_eq!(
        app.platform.shell_mut().take_desktop_request(),
        Some(DesktopRequest::Browse("https://example.invalid/".into()))
    );

    // The shortcut hides a terminal that has the keyboard.
    screen.set_keyboard(true);
    app.run(COMMAND_SHOW);
    assert!(!app.is_shown());
}

#[test]
fn programs_learn_the_size_and_the_colours_and_can_set_the_title() {
    let mut app = App::new("/bin/sh");
    app.run(COMMAND_SHOW);
    let screen = app.shell();
    screen.fit(WindowSize {
        num_lines: 7,
        num_cols: 60,
        cell_width: 8,
        cell_height: 16,
    });
    screen.set_colors(Colors {
        text: Rgb { r: 1, g: 2, b: 3 },
        background: Rgb { r: 0, g: 0, b: 0 },
    });
    screen.input(b"stty size; printf '\\033]0;My title\\007'\n".into());
    app.line("7 60");
    app.until("title", |platform| {
        (model(platform).tabs[0].detail == "My title").then_some(())
    });

    // The answer to a question for the colour comes as if it was typed.
    screen.input(
        b"stty raw -echo; printf '\\033]10;?\\007'; head -c 18 | tail -c 14; stty sane; echo\n"
            .into(),
    );
    app.until("colour", |platform| {
        let text = model(platform).screen?.picture().text();
        text.contains("rgb:0101/0202").then_some(())
    });

    // Lines that left the screen can be looked at, until they are cleared.
    screen.input(b"clear; seq 30\n".into());
    app.line("30");
    assert!(screen.picture().above > 20);
    screen.scroll(Scroll::Top);
    let picture = screen.picture();
    assert_eq!((picture.above, picture.below > 20), (0, true));
    screen.scroll_to(picture.below);
    assert_eq!(screen.picture().below, 0);
    app.run(COMMAND_CLEAR);
    // The shell leaves an empty line above when it draws its prompt again.
    app.until("an empty screen", |platform| {
        let picture = model(platform).screen?.picture();
        let is_drawn = picture.text().ends_with('$');
        (is_drawn && picture.above < 2 && !picture.text().contains("30")).then_some(())
    });
}

#[test]
fn a_terminal_closes_with_its_shell_and_asks_while_a_program_runs() {
    let mut app = App::new("/bin/sh");
    assert!(app.refusal(COMMAND_CLOSE).is_some());
    app.run(COMMAND_SHOW);
    let first = app.shell();
    app.run(COMMAND_NEW);
    app.until("second shell", |platform| {
        let model = model(platform);
        (model.screen.is_some_and(|screen| screen != first) && model.tabs.len() == 2).then_some(())
    });
    let second = app.shell();
    let ids: Vec<_> = model(&app.platform).tabs.iter().map(|tab| tab.id).collect();
    app.event(TerminalEvent::Show(ids[0]));
    assert_eq!(model(&app.platform).screen.as_ref(), Some(&first));
    app.event(TerminalEvent::Show(ids[1]));

    // The end of the shell closes its terminal, and the other one is in front.
    second.input(b"exit\n".into());
    app.until("one terminal", |platform| {
        (model(platform).tabs.len() == 1).then_some(())
    });
    assert_eq!(model(&app.platform).screen.as_ref(), Some(&first));

    first.paste("sleep 100");
    first.input(b"\r".into());
    app.until("sleep", |platform| {
        (model(platform).tabs[0].title == "sleep").then_some(())
    });
    // Only the line that the program is writing stays.
    app.run(COMMAND_CLEAR);
    app.until("an empty screen", |_| {
        let picture = first.picture();
        (picture.text().is_empty() && picture.above == 0).then_some(())
    });
    let asked = app.end(COMMAND_CLOSE, false);
    assert!(asked.starts_with("sleep is still running"), "{asked}");
    assert_eq!(model(&app.platform).tabs.len(), 1);
    app.end(COMMAND_CLOSE, true);
    assert!(model(&app.platform).tabs.is_empty());
    assert!(!app.is_shown());
}

#[test]
fn a_terminal_opens_in_the_folder_that_is_selected() {
    let mut app = App::new("/bin/sh");
    let view = ViewId::literal(retrowork_projects::VIEW_FILES);
    let files = ViewTarget::View(view.clone());
    let row = |platform: &Platform, name: &str| {
        let Some(ViewContent::Tree(tree)) = platform.view_content(&view) else {
            panic!("a tree")
        };
        let mut rows = tree.visible().into_iter();
        let row = rows.find(|(_, node)| node.label == name);
        row.map(|(_, node)| node.id.clone())
    };
    let folder = row(&app.platform, "notes").expect("the folder is listed");
    app.platform
        .view_event(&files, ViewEvent::TreeSelect(folder.clone()))
        .unwrap();
    app.run(COMMAND_OPEN_HERE);
    let screen = app.shell();
    assert_eq!(screen.folder(), Some(app.root.join("notes")));
    assert_eq!(model(&app.platform).tabs[0].folder, "notes");

    // From the menu of a file it is the folder with the file.
    app.platform
        .view_event(&files, ViewEvent::TreeToggle(folder))
        .unwrap();
    let file = app.until("file", |platform| row(platform, "one.txt"));
    app.platform
        .view_event(&files, ViewEvent::TreeSelect(file))
        .unwrap();
    let from_menu = json!({ "tree": true });
    app.platform
        .execute(&CommandId::literal(COMMAND_OPEN_HERE), Some(&from_menu))
        .unwrap();
    assert_eq!(model(&app.platform).tabs.len(), 2);
    let screen = app.shell();
    assert_eq!(screen.folder(), Some(app.root.join("notes")));
}

#[test]
fn a_shell_that_cannot_run_says_why() {
    let mut app = App::new("/nowhere/shell");
    app.run(COMMAND_SHOW);
    // Looking at the screen while a program ends can cost its last words.
    app.until("end", |platform| {
        model(platform).screen?.has_ended().then_some(())
    });
    let text = app.until("reason", |platform| {
        let text = model(platform).screen?.picture().text();
        text.contains("The shell ended with").then_some(text)
    });
    assert!(text.contains("/nowhere/shell"), "{text}");
    let note = |platform: &Platform| {
        let picture = model(platform).screen.unwrap().picture();
        picture
            .rows
            .concat()
            .into_iter()
            .any(|part| part.look.flags.contains(Flags::DIM))
    };
    assert!(note(&app.platform));
    app.run(COMMAND_CLOSE);
    assert!(model(&app.platform).tabs.is_empty());
}

/// The program of a project takes what the user types. What it wrote stays, and
/// its next run takes the same place.
#[test]
fn a_program_of_the_project_runs_in_a_terminal() {
    let configuration = "version = 1\nname = \"hall\"\nprovider = \"greeter\"\n\n[[run]]\nname = \"Hello\"\nunit = \"hall\"\n\
                         target = \"greet\"\nterminal = true\n\
                         environment = { GREETING = \"Hello\" }\n";
    let mut app = App::with_files(
        "/bin/sh",
        &[("greet", "x"), (".retrowork/project.toml", configuration)],
    );
    // The run configuration does it for Run.
    let chosen = json!({ "name": "Hello" });
    let select = CommandId::literal(COMMAND_SELECT_RUN);
    app.platform.execute(&select, Some(&chosen)).unwrap();
    app.run(COMMAND_RUN);
    let asks = |platform: &Platform| {
        let screen = model(platform).screen?;
        let is_waiting = !screen.has_ended() && screen.picture().text().ends_with("Who?");
        is_waiting.then_some(screen)
    };
    let first = app.until("question", asks);
    assert!(app.is_shown());
    // The user waited for the program, so the keyboard is there.
    assert!(model(&app.platform).wishes.keyboard.get());
    first.input(b"you\r".into());
    let ended = |platform: &Platform| {
        let model = model(platform);
        let screen = model.screen.filter(|_| model.tabs[0].folder == "ended")?;
        // The terminal writes this a moment after the end.
        let picture = screen.picture();
        (picture.text().contains("[The program ended")).then_some(picture)
    };
    let picture = app.until("end", ended);
    assert!(picture.text().contains("Hello you, see notes/one.txt:2"));
    assert!(picture.text().ends_with("[The program ended]"));
    assert_eq!(model(&app.platform).tabs[0].title, "Hello");
    let place = Target::File(
        app.root.join("notes/one.txt"),
        TextPoint { line: 2, column: 1 },
    );
    let link = app.until("link", |_| first.links(&picture).pop());
    assert_eq!(link.target, place);

    app.run(COMMAND_RERUN_LAST);
    let second = app.until("question", asks);
    assert_ne!(second, first);
    second.input(b"\r".into());
    let picture = app.until("end", ended);
    assert!(
        picture
            .text()
            .ends_with("[The program ended with exit status: 1]")
    );
    assert_eq!(model(&app.platform).tabs.len(), 1);

    // Without a configuration it is a command of its own. Nothing runs that
    // could not be built.
    let none = json!({ "name": null });
    app.platform.execute(&select, Some(&none)).unwrap();
    fs::write(app.root.join("greet"), "").unwrap();
    app.run(COMMAND_RUN_HERE);
    app.until("failure", |platform| {
        platform.shell().status().contains("failed").then_some(())
    });
    assert_eq!(model(&app.platform).screen, Some(second));
    fs::write(app.root.join("greet"), "x").unwrap();
    app.run(COMMAND_RUN_HERE);
    app.until("question", asks);
    assert_eq!(model(&app.platform).tabs.len(), 2);
    app.end(COMMAND_CLOSE, true);
    assert_eq!(model(&app.platform).tabs.len(), 1);
}
