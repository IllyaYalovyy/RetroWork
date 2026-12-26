//! The Terminal module through the platform's public API, with a real shell.

use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

use retrowork_editor::EditorModule;
use retrowork_platform::{
    CommandId, DesktopRequest, NativeValue, Platform, TextPoint, ViewContent, ViewEvent, ViewId,
    ViewTarget,
};
use retrowork_projects::{COMMAND_OPEN, ProjectWorkspace, ProjectsModule};
use retrowork_terminal::{
    COMMAND_CLEAR, COMMAND_CLOSE, COMMAND_COPY, COMMAND_NEW, COMMAND_OPEN as COMMAND_OPEN_HERE,
    COMMAND_SHOW, Colors, Flags, Place, Rgb, Screen, Scroll, Selecting, Target, TerminalEvent,
    TerminalModel, TerminalModule, VIEW_TERMINAL, WindowSize,
};
use serde_json::json;

/// A window with a project whose shells run `shell`.
struct App {
    platform: Platform,
    root: PathBuf,
    _folder: tempfile::TempDir,
}

impl App {
    fn new(shell: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap().join("project");
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::write(root.join("notes/one.txt"), "first\nsecond\n").unwrap();
        let settings = folder.path().join("settings.toml");
        fs::write(&settings, format!("[terminal]\nshell = \"{shell}\"\n")).unwrap();
        let mut platform = Platform::builder()
            .user_settings(settings)
            .module(EditorModule)
            .module(ProjectsModule::default())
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

    let link = screen.links(&screen.picture()).pop().unwrap();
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
    let picture = first.picture();
    assert!(picture.text().lines().count() < 2 && picture.above == 0);
    app.run(COMMAND_CLOSE);
    let asked = app.platform.shell_mut().take_confirmation().unwrap();
    assert!(
        asked
            .question()
            .detail
            .starts_with("sleep is still running")
    );
    app.platform.answer_confirmation(&asked, false);
    assert_eq!(model(&app.platform).tabs.len(), 1);
    app.run(COMMAND_CLOSE);
    let asked = app.platform.shell_mut().take_confirmation().unwrap();
    app.platform.answer_confirmation(&asked, true);
    assert!(model(&app.platform).tabs.is_empty());
    assert!(!app.is_shown());
}

#[test]
fn a_terminal_opens_in_the_folder_that_is_selected() {
    let mut app = App::new("/bin/sh");
    let id = app
        .platform
        .view_content(&ViewId::literal(retrowork_projects::VIEW_FILES));
    let Some(ViewContent::Tree(tree)) = id else {
        panic!("a tree")
    };
    let folder = (tree.visible().into_iter())
        .find(|(_, node)| node.label == "notes")
        .map(|(_, node)| node.id.clone())
        .expect("the folder is listed");
    let files = ViewTarget::View(ViewId::literal(retrowork_projects::VIEW_FILES));
    app.platform
        .view_event(&files, ViewEvent::TreeSelect(folder))
        .unwrap();
    app.run(COMMAND_OPEN_HERE);
    let screen = app.shell();
    assert_eq!(screen.folder(), Some(app.root.join("notes")));
    assert_eq!(model(&app.platform).tabs[0].folder, "notes");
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
