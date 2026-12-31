//! The headless driver: the workbench in a window of GPUI's test platform,
//! with input delivered as platform events, and the windows, files and ids that
//! several modules of the suite use.

use super::*;
use futures::FutureExt as _;
use retrowork_platform::test_support::write_script;
use retrowork_testkit::scenarios::git_fixture;

/// How long GPUI waits under a resting pointer before it shows a tooltip.
const TOOLTIP_DELAY: Duration = Duration::from_millis(500);

/// The workbench in a window of GPUI's test platform, as a [`UiDriver`].
pub(crate) struct Headless {
    pub(crate) cx: TestAppContext,
    pub(crate) window: AnyWindowHandle,
    pub(crate) workbench: Entity<Workbench>,
    /// The folder whose files the steps may read and change; without it
    /// they cannot.
    pub(crate) files: Option<PathBuf>,
    modifiers: Modifiers,
}

impl Headless {
    pub(crate) fn launch(cx: &mut TestAppContext, platform: Platform) -> Self {
        Self::launch_sized(cx, platform, (1200, 780))
    }

    /// Opens the workbench in a window of `width` by `height` logical pixels.
    pub(crate) fn launch_sized(
        cx: &mut TestAppContext,
        platform: Platform,
        (width, height): (u16, u16),
    ) -> Self {
        // Files are read on other threads, whose answers wake the window.
        cx.background_executor.allow_parking();
        let opening = cx.update(|cx| {
            retrowork_workbench::init(cx);
            open_workbench(
                platform,
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        size: size(px(width.into()), px(height.into())),
                    })),
                    ..Default::default()
                },
                cx,
            )
        });
        cx.run_until_parked();
        let (window, workbench) = opening
            .now_or_never()
            .expect("the window opened")
            .expect("open the workbench window");
        Self {
            cx: cx.clone(),
            window,
            workbench,
            files: None,
            modifiers: Modifiers::default(),
        }
    }

    /// Quits. Everything is written and the window is gone when this returns, so the
    /// application can be started again with the same state.
    pub(crate) fn quit(self) {
        let Self {
            mut cx,
            window,
            workbench,
            ..
        } = self;
        let shutdown = cx.read(|cx| workbench.read(cx).platform().begin_shutdown());
        if let Some(shutdown) = shutdown {
            shutdown.shutdown(Duration::from_secs(5)).unwrap();
        }
        drop(workbench);
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
        // The next update drops the platform, which holds the lock of its recovery file.
        cx.update(|_| ());
    }

    pub(crate) fn frame(&mut self) {
        self.cx.run_until_parked();
        self.cx
            .update_window(self.window, |_, window, cx| {
                window.simulate_next_frame(cx);
                window.refresh();
                window.draw(cx).clear(cx);
            })
            .expect("the test window is open");
    }

    /// Holds exactly `modifiers` down from now on.
    pub(crate) fn hold(&mut self, modifiers: Modifiers) {
        self.modifiers = modifiers;
        self.events().simulate_modifiers_change(modifiers);
        self.frame();
    }

    fn events(&mut self) -> VisualTestContext {
        VisualTestContext::from_window(self.window, &self.cx)
    }
}

impl UiDriver for Headless {
    fn snapshot(&mut self) -> Outcome<UiSnapshot> {
        self.frame();
        let workbench = self.workbench.clone();
        let snapshot = self
            .cx
            .update_window(self.window, |_, window, cx| {
                workbench.read(cx).snapshot(window)
            })
            .map_err(|error| error.to_string())?;
        snapshot.validate()?;
        Ok(snapshot)
    }

    fn trace_since(&mut self, after: u64) -> Outcome<Vec<TraceEvent>> {
        // The workbench yields between inbox batches until the next frame.
        self.frame();
        let workbench = self.workbench.clone();
        Ok(self
            .cx
            .read(|cx| workbench.read(cx).platform().shell().trace().since(after)))
    }

    fn pointer_move(&mut self, (x, y): (f32, f32)) -> Outcome {
        self.frame();
        self.events().simulate_event(MouseMoveEvent {
            position: point(px(x), px(y)),
            pressed_button: None,
            modifiers: self.modifiers,
        });
        Ok(())
    }

    /// The test clock moves only when told to, so resting the pointer
    /// advances it by GPUI's tooltip delay.
    fn hover(&mut self, at: (f32, f32)) -> Outcome {
        self.pointer_move(at)?;
        self.frame();
        self.cx.executor().advance_clock(TOOLTIP_DELAY);
        self.frame();
        Ok(())
    }

    fn pointer_click(&mut self, x: f32, y: f32, count: usize) -> Outcome {
        let position = point(px(x), px(y));
        let modifiers = self.modifiers;
        self.pointer_move((x, y))?;
        for click_count in 1..=count {
            self.frame();
            self.events().simulate_event(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers,
                click_count,
                first_mouse: false,
            });
            self.frame();
            self.events().simulate_event(MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers,
                click_count,
            });
        }
        self.frame();
        Ok(())
    }

    fn pointer_right_click(&mut self, x: f32, y: f32) -> Outcome {
        let position = point(px(x), px(y));
        let modifiers = Modifiers::default();
        self.frame();
        self.events().simulate_event(MouseMoveEvent {
            position,
            pressed_button: None,
            modifiers,
        });
        self.frame();
        self.events().simulate_event(MouseDownEvent {
            button: MouseButton::Right,
            position,
            modifiers,
            click_count: 1,
            first_mouse: false,
        });
        self.frame();
        self.events().simulate_event(MouseUpEvent {
            button: MouseButton::Right,
            position,
            modifiers,
            click_count: 1,
        });
        self.frame();
        Ok(())
    }

    fn pointer_drag(&mut self, from: (f32, f32), to: (f32, f32)) -> Outcome {
        let at = |(x, y): (f32, f32)| point(px(x), px(y));
        let modifiers = Modifiers::default();
        self.frame();
        self.events().simulate_event(MouseMoveEvent {
            position: at(from),
            pressed_button: None,
            modifiers,
        });
        self.frame();
        self.events().simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: at(from),
            modifiers,
            click_count: 1,
            first_mouse: false,
        });
        for step in 1..=4 {
            let share = step as f32 / 4.;
            let position = at((
                from.0 + (to.0 - from.0) * share,
                from.1 + (to.1 - from.1) * share,
            ));
            self.frame();
            self.events().simulate_event(MouseMoveEvent {
                position,
                pressed_button: Some(MouseButton::Left),
                modifiers,
            });
        }
        self.frame();
        self.events().simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: at(to),
            modifiers,
            click_count: 1,
        });
        self.frame();
        Ok(())
    }

    fn pointer_scroll(&mut self, at: (f32, f32), notches: i32) -> Outcome {
        self.pointer_move(at)?;
        self.frame();
        if notches == 0 {
            // A zero-notch gesture hovers at the pointer.
            self.cx
                .background_executor
                .advance_clock(Duration::from_secs(1));
            self.frame();
            return Ok(());
        }
        let position = point(px(at.0), px(at.1));
        self.events().simulate_event(ScrollEvent {
            position,
            delta: ScrollDelta::Lines(point(0., -(notches as f32))),
            ..ScrollEvent::default()
        });
        self.frame();
        Ok(())
    }

    fn key(&mut self, chord: &str) -> Outcome {
        self.frame();
        let os = self.cx.read(|cx| cx.platform_info().os);
        let keystroke = Keystroke::parse_with_os(chord, os).map_err(|error| error.to_string())?;
        if ["enter", "tab"].contains(&keystroke.key.as_str()) {
            // The toolkit's simulation would also type a character, which the
            // desktop does not.
            self.events().simulate_event(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
        } else {
            self.cx.dispatch_keystroke(self.window, keystroke.clone());
        }
        self.events().simulate_event(KeyUpEvent { keystroke });
        self.frame();
        Ok(())
    }

    fn text(&mut self, text: &str) -> Outcome {
        self.frame();
        for character in text.chars() {
            let key = match character {
                ' ' => "space".to_owned(),
                other => other.to_string(),
            };
            self.cx.dispatch_keystroke(
                self.window,
                Keystroke {
                    modifiers: Modifiers::default(),
                    key,
                    key_char: Some(character.to_string()),
                },
            );
            self.frame();
        }
        Ok(())
    }

    fn choose_folder(&mut self, path: Option<&str>) -> Outcome {
        self.frame();
        if !self.cx.did_prompt_for_paths() {
            return Err("the workbench did not open a folder picker".into());
        }
        let folder = self.files.as_ref().ok_or("no private fixture directory")?;
        let choice = path.map(|path| vec![folder.join(path)]);
        self.cx.simulate_path_prompt_response(|options| {
            assert!(options.directories && !options.files && !options.multiple);
            choice
        });
        self.frame();
        Ok(())
    }

    fn change_file(&mut self, path: &str, change: FileChange<'_>) -> Outcome {
        let folder = self.files.as_ref().ok_or("no private fixture directory")?;
        let path = folder.join(path);
        match change {
            FileChange::Write(contents) => fs::write(path, contents),
            FileChange::Replace(contents) => tempfile::NamedTempFile::new_in(
                path.parent().expect("fixture file"),
            )
            .and_then(|mut file| {
                file.write_all(contents.as_bytes())?;
                file.persist(path)?;
                Ok(())
            }),
            FileChange::Remove => fs::remove_file(path),
            FileChange::Rename(destination) => fs::rename(path, folder.join(destination)),
        }
        .map_err(|error| error.to_string())
    }

    fn read_file(&mut self, path: &str) -> Outcome<String> {
        let folder = self.files.as_ref().ok_or("no private fixture directory")?;
        fs::read_to_string(folder.join(path)).map_err(|error| error.to_string())
    }

    fn named_packages(&self) -> Option<&'static [&'static str]> {
        scenarios::named_by_headless(std::thread::current().name()?)
    }

    fn pause(&mut self) {
        self.cx.run_until_parked();
    }

    fn patience(&self) -> Duration {
        // Conditions that wait for a worker thread (saving, reading files)
        // depend on wall-clock time, and a loaded machine can take far longer
        // than the executor needs. Waits that succeed return at once, so
        // only a failing wait pays this.
        Duration::from_secs(10)
    }
}

fn packages_dir() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages"))
}

pub(crate) fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// A packages directory with the sample workspace only. The process-plugin
/// package is left out: its executable is not built for headless tests.
pub(crate) fn sample_packages() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    copy_dir(
        &packages_dir().join("sample-workspace"),
        &directory.path().join("sample-workspace"),
    );
    directory
}

pub(crate) fn demo_platform(packages: &Path, state_dir: Option<&Path>) -> Platform {
    let platform = build_platform(&Options {
        samples: true,
        packages: Some(packages.to_owned()),
        state_dir: state_dir.map(Path::to_owned),
        ..Options::default()
    });
    for module in platform.modules().iter() {
        assert!(module.is_active(), "{:?}", module.state);
    }
    platform
}

/// Opens the source before the test launches the window.
pub(crate) fn open_test_source(mut platform: Platform, path: &Path) -> Platform {
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        path.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    platform
}

/// Runs Git commands in `root`.
pub(crate) fn git(root: &Path, commands: &[&[&str]]) {
    let identity = [
        "-c",
        "user.name=RetroWork",
        "-c",
        "user.email=test@example.invalid",
    ];
    for args in commands {
        git_fixture(root, &[&identity, *args].concat()).unwrap();
    }
}

/// The id of the row of `file` in the Files tree of the first project.
pub(crate) fn row(file: &str) -> String {
    format!("view.projects.files.node.p1/files/file:{file}")
}

/// Commits a few files in `root`, changes some, and opens the folder.
pub(crate) fn project_window(cx: &mut TestAppContext, root: &Path) -> Headless {
    fs::create_dir(root.join("sub")).unwrap();
    for name in ["a.txt", "b.txt", "sub/c.txt"] {
        fs::write(root.join(name), format!("text of {name}\n")).unwrap();
    }
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.name", "Fixture"],
        &["config", "user.email", "fixture@example.invalid"],
        &["config", "commit.gpgsign", "false"],
        &["add", "."],
        &["commit", "-m", "Base"],
    ] {
        git_fixture(root, args).unwrap();
    }
    for name in ["a.txt", "b.txt"] {
        fs::write(root.join(name), format!("new text of {name}\n")).unwrap();
    }
    // Places that neither the files nor the changes show.
    let history = Some(root.join(".git/history"));
    let mut platform = Platform::builder()
        .user_settings(root.join(".git/retrowork.toml"))
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(retrowork_git::GitModule)
        .module(retrowork_local_history::LocalHistoryModule::with_folder(
            history,
        ))
        // It has another use for F2, which must not get in the way.
        .module(retrowork_language_server::LanguageServerModule)
        .build();
    let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
    let args = serde_json::json!({ "directory": root });
    platform.execute(&open, Some(&args)).unwrap();
    let mut driver = Headless::launch_sized(cx, platform, (1400, 900));
    driver.files = Some(root.to_owned());
    driver
}

/// The middle of the element `id`.
pub(crate) fn middle(ui: &mut Ui<'_>, id: &str) -> (f32, f32) {
    let bounds = ui.visible(id).unwrap().bounds;
    (bounds.x + bounds.width / 2., bounds.y + bounds.height / 2.)
}

/// Has `script` answer in the place of Claude, as the settings in `folder` say.
pub(crate) fn answer_with(folder: &Path, script: &str) {
    let program = folder.join("claude");
    write_script(&program, script);
    let settings = format!("[assistant]\nprovider = \"claude\"\nclaude-program = {program:?}\n");
    fs::write(folder.join("settings.toml"), settings).unwrap();
}
