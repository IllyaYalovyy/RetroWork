//! Headless GPUI interaction tests.
//!
//! Tier: **headless GPUI**. The real `Workbench` view is laid out in a window
//! of GPUI's test platform. Input enters as platform events (pointer down/up
//! at coordinates, key down/up) and goes through GPUI's real hit testing,
//! focus handling and key dispatch. Nothing is drawn to a screen and there is
//! no operating system input here; `retrowork-e2e` covers that.
//!
//! The scenarios are the same functions the end-to-end runner executes.

use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use gpui::{
    AnyWindowHandle, AppContext as _, Bounds, Entity, InputEvent as _, KeyUpEvent, Keystroke,
    Modifiers, ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext, WindowBounds, WindowOptions,
    point, px, size,
};
use retrowork_demo::{Options, build_platform};
use retrowork_logs::LogsModule;
use retrowork_platform::{
    ActivationContext, ActivationError, CommandId, Dependency, DockLayout, GutterMark, LoadOutcome,
    MenuContext, MenuId, Module, ModuleManifest, Package, Platform, PlatformBuilder, PropertyModel,
    Shell, StateStore, Tone, TraceEvent, ViewContent, ViewId, ViewLocation, ViewProvider,
    core::{COMMAND_CLEAR_OUTPUT, MENU_TOOLS, VIEW_OUTPUT},
};
use retrowork_testkit::{
    driver::{FileChange, Outcome, Ui, UiDriver},
    sabotage::{Fault, Sabotage},
    scenarios::{self, SOURCE_AUTH, TAB_API, TAB_AUTH},
};
use retrowork_workbench::{Workbench, open_workbench, semantics::UiSnapshot};

/// How long GPUI waits under a resting pointer before it shows a tooltip.
const TOOLTIP_DELAY: Duration = Duration::from_millis(500);

struct Headless {
    cx: TestAppContext,
    window: AnyWindowHandle,
    workbench: Entity<Workbench>,
    files: Option<PathBuf>,
    modifiers: Modifiers,
}

impl Headless {
    fn launch(cx: &mut TestAppContext, platform: Platform) -> Self {
        Self::launch_sized(cx, platform, (1200, 780))
    }

    /// Opens the workbench in a window of `width` by `height` logical pixels.
    fn launch_sized(
        cx: &mut TestAppContext,
        platform: Platform,
        (width, height): (u16, u16),
    ) -> Self {
        let (window, workbench) = cx.update(|cx| {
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
            .expect("open the workbench window")
        });
        cx.run_until_parked();
        Self {
            cx: cx.clone(),
            window,
            workbench,
            files: None,
            modifiers: Modifiers::default(),
        }
    }

    fn frame(&mut self) {
        self.cx.run_until_parked();
        self.cx
            .update_window(self.window, |_, window, cx| {
                window.simulate_next_frame(cx);
                window.refresh();
                window.draw(cx).clear(cx);
            })
            .expect("the test window is open");
    }

    fn events(&mut self) -> VisualTestContext {
        VisualTestContext::from_window(self.window, &self.cx)
    }
}

impl UiDriver for Headless {
    fn input_route(&self) -> &'static str {
        "gpui-test-platform"
    }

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

    fn control_key(&mut self, held: bool) -> Outcome {
        self.frame();
        self.modifiers.control = held;
        self.events().simulate_event(ModifiersChangedEvent {
            modifiers: self.modifiers,
            ..Default::default()
        });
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
        self.cx.dispatch_keystroke(self.window, keystroke.clone());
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

    fn pause(&mut self) {
        self.cx.run_until_parked();
    }

    fn patience(&self) -> Duration {
        // Conditions that wait for a worker thread (saving, reading files)
        // depend on wall-clock time, and a loaded machine can take far longer
        // than the executor needs. Waits that succeed return at once, so
        // only a failing wait pays this. Tests that expect a failure pass a
        // short patience through `Sabotage`.
        Duration::from_secs(10)
    }
}

fn packages_dir() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages"))
}

fn copy_dir(from: &Path, to: &Path) {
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
fn sample_packages() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    copy_dir(
        &packages_dir().join("sample-workspace"),
        &directory.path().join("sample-workspace"),
    );
    directory
}

fn demo_platform(packages: &Path, state_dir: Option<&Path>) -> Platform {
    let platform = build_platform(&Options {
        samples: true,
        packages: Some(packages.to_owned()),
        state_dir: state_dir.map(Path::to_owned),
        ..Options::default()
    });
    for module in platform.modules() {
        assert!(module.is_active(), "{:?}", module.state);
    }
    platform
}

fn run(name: &str, driver: &mut dyn UiDriver) -> Outcome {
    let scenario = scenarios::find(name).unwrap_or_else(|| panic!("no scenario `{name}`"));
    (scenario.run)(&mut Ui::new(driver))
}

fn pass(name: &str, cx: &mut TestAppContext) {
    if name == scenarios::RUST_STATUS {
        if std::env::var_os("RUSTUP_TOOLCHAIN").is_some() {
            // Let rustup read the private toolchain paths from the two projects.
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "rust_and_cargo_status", "--nocapture"])
                .env_remove("RUSTUP_TOOLCHAIN")
                .env_remove("RUSTUP_TOOLCHAIN_SOURCE")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        cx.background_executor.allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        // Native evidence can be written beneath the repository's Cargo workspace.
        fs::write(fixture.path().join("Cargo.toml"), "[workspace]\n").unwrap();
        scenarios::seed_verification(fixture.path()).unwrap();
        let platform = build_platform(&Options {
            state_dir: Some(fixture.path().join("state")),
            settings: Some(fixture.path().join("config/settings.toml")),
            ..Options::default()
        });
        let mut driver = Headless::launch_sized(cx, platform, scenarios::NARROW_WINDOW);
        driver.files = Some(fixture.path().to_owned());
        scenarios::prepare_status_retry(&mut Ui::new(&mut driver)).unwrap();
        {
            let mut broken =
                Sabotage::new(&mut driver, Fault::DropPointer, Duration::from_millis(150));
            expect_failure(
                scenarios::retry_status_check(&mut Ui::new(&mut broken)),
                "status.check-now",
            );
        }
        {
            let mut broken =
                Sabotage::new(&mut driver, Fault::DropPointer, Duration::from_millis(150));
            expect_failure(
                scenarios::read_check_failure(&mut Ui::new(&mut broken)),
                "status.cargo",
            );
        }
        let mut ui = Ui::new(&mut driver);
        ui.expect_text("status.workspace", "Workspace: verify-beta")
            .unwrap();
        ui.expect_text("status.cargo", "Cargo: Check source errors")
            .unwrap();
        scenarios::read_check_failure(&mut ui).unwrap();
        scenarios::finish_status(&mut ui).unwrap();
        return;
    }
    if name == scenarios::KEYBOARD_SHORTCUTS {
        cx.background_executor.allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        let platform = build_platform(&Options {
            settings: Some(fixture.path().join("config/settings.toml")),
            ..Options::default()
        });
        let mut driver = Headless::launch(cx, platform);
        driver.files = Some(fixture.path().to_owned());
        run(name, &mut driver).unwrap();
        return;
    }
    if name == scenarios::EXTERNAL_TERMINAL {
        cx.background_executor.allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        scenarios::seed_terminal(fixture.path(), false).unwrap();
        let mut platform = Platform::builder()
            .module(retrowork_workbench::views::WorkbenchModule)
            .module(retrowork_editor::EditorModule)
            .module(retrowork_projects::ProjectsModule::default())
            .user_settings(fixture.path().join("config/settings.toml"))
            .build();
        let args = serde_json::json!({ "directory": fixture.path().join("terminal-project") });
        platform
            .execute(
                &CommandId::literal(retrowork_projects::COMMAND_OPEN),
                Some(&args),
            )
            .unwrap();
        let mut driver = Headless::launch(cx, platform);
        driver.files = Some(fixture.path().to_owned());
        run(name, &mut driver).unwrap();
        return;
    }
    if name == scenarios::EDITOR_GROUPS {
        // rust-analyzer and Cargo run on their own threads.
        cx.background_executor.allow_parking();
        let folder = tempfile::tempdir().unwrap();
        let mut driver = groups_window(cx, folder.path());
        if let Err(error) = run(name, &mut driver) {
            panic!("scenario `{name}` failed: {error}");
        }
        return;
    }
    let packages = sample_packages();
    let mut driver = Headless::launch(cx, demo_platform(packages.path(), None));
    if let Err(error) = run(name, &mut driver) {
        panic!("scenario `{name}` failed: {error}");
    }
}

/// A window of the application whose folder chooser offers the editor groups
/// fixture, copied to `fixtures/groups` in `folder`, which also holds the
/// state and settings.
fn groups_window(cx: &mut TestAppContext, folder: &Path) -> Headless {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects/groups");
    copy_dir(&fixture, &folder.join("fixtures/groups"));
    let platform = build_platform(&Options {
        state_dir: Some(folder.join("state")),
        settings: Some(folder.join("config/settings.toml")),
        ..Options::default()
    });
    let mut driver = Headless::launch(cx, platform);
    driver.files = Some(folder.to_owned());
    driver
}

#[gpui::test]
fn a_dropped_or_misaimed_click_on_a_tab_of_the_other_group_is_noticed(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let mut driver = groups_window(cx, folder.path());
    let mut ui = Ui::new(&mut driver);
    scenarios::prepare_groups(&mut ui).unwrap();
    let snapshot = ui
        .wait_for("the tabs of the first group", |_| true)
        .unwrap();
    let tab = |path: &str| {
        (snapshot.with_prefix("doc.tab.projects.source:").into_iter())
            .find(|tab| tab.id.ends_with(path))
            .unwrap()
            .bounds
    };
    let (main, notes) = (tab("/groups/src/main.rs"), tab("/groups/src/notes.rs"));
    // Into the title of the notes tab beside it, clear of its close button.
    let dx = notes.x + 20. - main.center().0;
    let expected = "groups/src/main.rs` selected = true";
    for fault in [Fault::DropPointer, Fault::MisaimPointer { dx, dy: 0. }] {
        let mut broken = Sabotage::new(&mut driver, fault, Duration::from_millis(300));
        expect_failure(
            scenarios::switch_group_tab(&mut Ui::new(&mut broken)),
            expected,
        );
    }
}

/// Opens the Git fixture as a project. The directory holds `git-project`.
fn launch_git_project(cx: &mut TestAppContext) -> (tempfile::TempDir, Headless) {
    cx.background_executor.allow_parking();
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("git-project");
    scenarios::seed_git(&root).unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .build();
    let args = serde_json::json!({ "directory": root });
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_OPEN),
            Some(&args),
        )
        .unwrap();
    let projects = platform
        .services()
        .get::<retrowork_projects::ProjectWorkspace>()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while projects.project().is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "Git fixture project did not open"
        );
        platform.wait(Duration::from_millis(20));
        platform.pump();
    }
    let mut driver = Headless::launch(cx, platform);
    driver.files = Some(fixture.path().to_owned());
    (fixture, driver)
}

#[gpui::test]
fn git_marks_stay_in_every_frame_while_editing(cx: &mut TestAppContext) {
    let (fixture, mut driver) = launch_git_project(cx);
    run(scenarios::GIT_MARKS, &mut driver).unwrap();
    let root = fixture.path().join("git-project");
    scenarios::check_git_marks(&mut Ui::new(&mut driver), &root).unwrap();
}

/// Adds a button beside the first line, which the next edit removes until the
/// plugin has looked at the text again.
struct LineAction;

impl Module for LineAction {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(
            "test.line-action",
            "Line Action",
            semver::Version::new(0, 1, 0),
        )
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.on_gutter_click(|_, _| Ok(()))?;
        let command = CommandId::literal("test.line-action.show");
        cx.command(command.clone(), "Show Line Action", |cx| {
            let document = cx.shell.active_document().expect("an open source");
            let revision = document.provider.session().expect("a source").revision();
            let mark = GutterMark {
                line: 1,
                kind: "test-line-action".into(),
                description: "Line action".into(),
            };
            cx.set_gutter_snapshot(document.id, revision, vec![(mark, Tone::Info)])
        })?;
        cx.context_menu_item(
            MenuContext::Gutter("test-line-action".into()),
            "run",
            "Run",
            command.clone(),
            None,
            10,
        )?;
        cx.key_binding("ctrl-alt-shift-y", command, None)
    }
}

#[gpui::test]
fn typing_moves_no_text_while_gutter_buttons_are_refreshed(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.txt");
    fs::write(&path, "note\n").unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(LineAction)
        .build();
    retrowork_editor::open_source_file(platform.shell_mut(), &path);
    platform.flush_requests().unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("ctrl-alt-shift-y").unwrap();
    ui.visible("doc.gutter-action.1").unwrap();
    let before = ui.visible("doc.caret").unwrap().bounds.x;
    ui.type_text("x").unwrap();
    ui.expect_absent("doc.gutter-action.1").unwrap();
    let typed = ui.visible("doc.caret").unwrap().bounds.x;
    assert!(
        (before..before + 15.).contains(&typed),
        "{before} then {typed}"
    );
}

#[gpui::test]
fn a_dropped_key_beside_git_marks_is_noticed(cx: &mut TestAppContext) {
    let (_fixture, mut driver) = launch_git_project(cx);
    scenarios::prepare_git_marks(&mut Ui::new(&mut driver)).unwrap();
    let mut broken = Sabotage::new(&mut driver, Fault::DropKeyboard, Duration::from_millis(300));
    let error = scenarios::extend_marked_line(&mut Ui::new(&mut broken)).unwrap_err();
    assert!(
        error.contains("timed out waiting for Ln 7, Col 9"),
        "{error}"
    );
}

#[gpui::test]
fn editable_git_review_through_project_view_and_editor(cx: &mut TestAppContext) {
    let (fixture, mut driver) = launch_git_project(cx);
    let root = fixture.path().join("git-project");
    scenarios::review_git_changes(&mut Ui::new(&mut driver)).unwrap();

    let output = std::process::Command::new("git")
        .current_dir(&root)
        .args(["add", "src/note.txt"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ui::new(&mut driver)
        .wait_for("staged text to clear the Git gutter", |frame| {
            frame.with_prefix("doc.gutter.").iter().all(|node| {
                node.value
                    .as_deref()
                    .is_none_or(|value| !value.contains("Git:"))
            }) && frame
                .with_prefix("view.git.changes.node.Staged:")
                .iter()
                .any(|node| node.label == "src/note.txt [Modified]")
        })
        .unwrap();
}

macro_rules! scenario_tests {
    ($($test:ident => $name:literal),* $(,)?) => {
        $(
            #[gpui::test]
            fn $test(cx: &mut TestAppContext) {
                pass($name, cx);
            }
        )*

        /// Every scenario that can run headless has a test above.
        #[test]
        fn all_headless_scenarios_are_run() {
            let run: &[&str] = &[$($name),*];
            for scenario in scenarios::SCENARIOS {
                assert_eq!(
                    run.contains(&scenario.name),
                    !scenario.native_only,
                    "scenario `{}`",
                    scenario.name
                );
            }
        }
    };
}

scenario_tests! {
    rust_and_cargo_status => "rust-and-cargo-status",
    keyboard_shortcuts => "keyboard-shortcuts",
    external_terminal => "external-terminal",
    native_plugin_view => "native-plugin-view",
    tree_selection_opens_log => "tree-selection-opens-log",
    tabs_and_panels_switch => "tabs-and-panels-switch",
    menu_by_pointer => "menu-by-pointer",
    toolbar_and_shortcut_run_plugin_command => "toolbar-and-shortcut-run-plugin-command",
    filter_by_keyboard => "filter-by-keyboard",
    declarative_package_contributions => "declarative-package-contributions",
    record_detail => "record-detail",
    command_error_is_visible => "command-error-is-visible",
    contributed_controls_reach_their_commands => "contributed-controls-reach-their-commands",
    dock_layout_controls => "dock-layout-controls",
    side_panes => "side-panes",
    editor_groups => "editor-groups",
}

#[gpui::test]
fn a_divider_released_before_the_next_frame_keeps_its_place(cx: &mut TestAppContext) {
    let packages = sample_packages();
    let mut driver = Headless::launch(cx, demo_platform(packages.path(), None));
    let before = Ui::new(&mut driver).visible("dock.left").unwrap().bounds;
    let (x, y) = (before.x + before.width, before.y + before.height / 2.);
    let moved = |dx: f32, dy: f32| MouseMoveEvent {
        position: point(px(x + dx), px(y + dy)),
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers::default(),
    };
    driver.pointer_move((x, y)).unwrap();
    driver.frame();
    driver.events().simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: moved(0., 0.).position,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    driver.frame();
    driver.events().simulate_event(moved(40., 0.));
    driver.frame();
    // The last moves and the release come before another frame is drawn.
    let released = MouseUpEvent {
        button: MouseButton::Left,
        position: moved(90., 5.).position,
        modifiers: Modifiers::default(),
        click_count: 1,
    };
    (driver.cx)
        .update_window(driver.window, |_, window, cx| {
            window.dispatch_event(moved(90., 0.).to_platform_input(), cx);
            window.dispatch_event(moved(90., 5.).to_platform_input(), cx);
            window.dispatch_event(released.to_platform_input(), cx);
        })
        .unwrap();
    let mut ui = Ui::new(&mut driver);
    ui.expect_extent("dock.left", false, before.width + 90.)
        .unwrap();
    ui.press("ctrl-b").unwrap();
    ui.expect_absent("dock.left").unwrap();
    ui.press("ctrl-b").unwrap();
    ui.expect_extent("dock.left", false, before.width + 90.)
        .unwrap();
}

#[gpui::test]
fn a_tree_stays_scrolled_when_other_docks_change(cx: &mut TestAppContext) {
    const FIRST_ROW: &str = "view.logs.sources.node.group:services";
    let packages = sample_packages();
    let mut driver = Headless::launch(cx, demo_platform(packages.path(), None));
    let mut ui = Ui::new(&mut driver);
    let top = |ui: &mut Ui<'_>| {
        let snapshot = ui.wait_for("the tree", |_| true).unwrap();
        snapshot.find(FIRST_ROW).unwrap().bounds.y
    };
    // A tall lower pane leaves the tree too little room for its rows.
    let lower = ui.visible("dock.left-lower").unwrap().bounds;
    let edge = (lower.x + lower.width / 2., lower.y);
    ui.drag(edge, (edge.0, 10.)).unwrap();
    let upper = ui.visible("dock.left").unwrap().bounds;
    let before = top(&mut ui);
    ui.scroll_at((upper.x + 60., upper.y + upper.height - 10.), 1)
        .unwrap();
    let scrolled = top(&mut ui);
    assert!(scrolled < before - 5., "{before} then {scrolled}");
    ui.press("ctrl-j").unwrap();
    ui.expect_absent("dock.bottom").unwrap();
    assert_eq!(top(&mut ui), scrolled);
}

/// A tall tree that follows the caret of the open source, and the same table
/// drawn by the workbench and by the component library.
struct SidebarPlugin;

/// The number of symbols in [`symbol_source`].
const SYMBOLS: usize = 120;

/// Source with a symbol on every even line and nothing on the lines between.
fn symbol_source() -> String {
    let symbols = (0..SYMBOLS).map(|row| format!("\nfn symbol_{row}() {{}}"));
    symbols.collect::<Vec<_>>().join("\n")
}

/// Lists the symbols of [`symbol_source`] and selects the one on the caret's
/// line, if any.
struct FollowingTree;

impl ViewProvider for FollowingTree {
    fn content(&self, shell: &Shell) -> ViewContent {
        let caret = (shell.active_document())
            .and_then(|document| document.provider.analysis_session())
            .map(|session| session.cursor());
        let node = |row: usize| retrowork_platform::TreeNode {
            status: None,
            kind: None,
            id: row.to_string(),
            label: format!("Symbol {row}"),
            children: Vec::new(),
            is_folder: false,
            expanded: false,
        };
        ViewContent::Tree(retrowork_platform::TreeModel {
            roots: (0..SYMBOLS).map(node).collect(),
            selected: (caret.filter(|caret| caret.line % 2 == 0))
                .map(|caret| (caret.line / 2 - 1).to_string()),
            follows: caret.map(retrowork_platform::Followed::Caret),
            ..Default::default()
        })
    }

    fn handle(
        &self,
        event: retrowork_platform::ViewEvent,
        cx: &mut retrowork_platform::CommandContext<'_>,
    ) -> Result<(), retrowork_platform::CommandError> {
        use retrowork_platform::ViewEvent::{TreeActivate, TreeSelect};
        if let TreeSelect(node) | TreeActivate(node) = event {
            let path = PathBuf::from(&cx.shell.active_document().unwrap().resource);
            let line = 2 * (node.parse::<usize>().unwrap() + 1);
            let point = retrowork_platform::TextPoint::new(line, 1);
            retrowork_editor::open_source(cx.shell, &path, point);
        }
        Ok(())
    }
}

/// A table drawn by the given control. Its selected row is shared.
struct WideTable(
    Rc<std::cell::Cell<Option<usize>>>,
    fn(retrowork_platform::TableModel) -> ViewContent,
);

impl ViewProvider for WideTable {
    fn content(&self, _: &Shell) -> ViewContent {
        let column = |title: &str, width| retrowork_platform::TableColumn {
            title: title.into(),
            width,
        };
        let row = |message: &str| retrowork_platform::TableRow {
            kind: None,
            cells: vec!["error".into(), message.into(), "main.rs:1".into()],
            tone: Tone::Error,
        };
        self.1(retrowork_platform::TableModel {
            columns: vec![
                column("Severity", Some(80.)),
                column("Message", None),
                column("Location", Some(120.)),
            ],
            rows: Rc::new(vec![row("mismatched types"), row("unresolved module")]),
            selected: self.0.get(),
            filter: None,
            summary: String::new(),
        })
    }

    fn handle(
        &self,
        event: retrowork_platform::ViewEvent,
        _: &mut retrowork_platform::CommandContext<'_>,
    ) -> Result<(), retrowork_platform::CommandError> {
        if let retrowork_platform::ViewEvent::RowSelect(row) = event {
            self.0.set(Some(row));
        }
        Ok(())
    }
}

impl Module for SidebarPlugin {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.sidebar", "Sidebar", semver::Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.view(
            ViewId::literal("test.tree"),
            "Tree",
            ViewLocation::LeftLower,
            0,
            Rc::new(FollowingTree),
        )?;
        let selected = Rc::default();
        for (id, title, draw) in [
            ("test.table", "Table", ViewContent::Table as fn(_) -> _),
            ("test.grid", "Grid", ViewContent::ComponentTable),
        ] {
            let provider = Rc::new(WideTable(Rc::clone(&selected), draw));
            cx.view(
                ViewId::literal(id),
                title,
                ViewLocation::Bottom,
                0,
                provider,
            )?;
        }
        Ok(())
    }
}

#[gpui::test]
fn a_tree_that_follows_the_caret_keeps_its_node_in_view(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("symbols.txt");
    fs::write(&path, symbol_source()).unwrap();
    let platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(SidebarPlugin)
        .build();
    let mut driver = Headless::launch(cx, open_test_source(platform, &path));
    let mut ui = Ui::new(&mut driver);
    let node = |row: usize| format!("view.test.tree.node.{row}");
    // Whether the row is highlighted, and how much of it is in view.
    let seen = |ui: &mut Ui<'_>, row: usize| {
        let snapshot = ui.wait_for("the tree", |_| true).unwrap();
        let node = snapshot.find(&node(row)).unwrap();
        let height = node.visible.map_or(0., |visible| visible.height);
        (node.selected, height / node.bounds.height)
    };
    const SHOWN: (bool, f32) = (true, 1.);
    let last = SYMBOLS - 1;
    ui.click("doc.source").unwrap();
    ui.press("ctrl-end").unwrap();
    assert_eq!(seen(&mut ui, last), SHOWN);
    ui.press("ctrl-home").unwrap();
    assert_eq!(seen(&mut ui, last), (false, 1.), "no symbol, no scrolling");
    ui.press("down").unwrap();
    assert_eq!(seen(&mut ui, 0), SHOWN);

    // The user can look elsewhere until the caret moves, even on its line.
    let list = ui.visible("dock.left-lower").unwrap().bounds;
    let look_elsewhere = |ui: &mut Ui<'_>| {
        ui.scroll_at(list.center(), 5).unwrap();
        assert_eq!(seen(ui, 0), (true, 0.));
    };
    look_elsewhere(&mut ui);
    ui.press("ctrl-j").unwrap();
    assert_eq!(seen(&mut ui, 0), (true, 0.));
    ui.press("right").unwrap();
    assert_eq!(seen(&mut ui, 0), SHOWN);
    ui.press("left").unwrap();

    // Showing the tree again finds the node, though the caret did not move.
    look_elsewhere(&mut ui);
    ui.press("ctrl-b").unwrap();
    ui.expect_absent("dock.left-lower").unwrap();
    ui.press("ctrl-b").unwrap();
    assert_eq!(seen(&mut ui, 0), SHOWN);

    // Leaving the symbol and coming back to the same place is a move too.
    look_elsewhere(&mut ui);
    ui.press("up").unwrap();
    ui.expect_text_contains("doc.position", "Ln 1, Col 1")
        .unwrap();
    assert_eq!(seen(&mut ui, 0), (false, 0.));
    ui.press("down").unwrap();
    ui.expect_text_contains("doc.position", "Ln 2, Col 1")
        .unwrap();
    assert_eq!(seen(&mut ui, 0), SHOWN);

    // So is the first move after clicks that left the caret where it was.
    ui.double_click(&node(0)).unwrap();
    look_elsewhere(&mut ui);
    ui.press("right").unwrap();
    assert_eq!(seen(&mut ui, 0), SHOWN);

    // A click on a cut-off row leaves it under the pointer.
    ui.scroll_at(list.center(), 10).unwrap();
    let snapshot = ui.wait_for("the tree", |_| true).unwrap();
    let cut = (snapshot.with_prefix("view.test.tree.node.").into_iter())
        .find(|node| {
            let height = node.visible.map_or(0., |visible| visible.height);
            height > 2. && height < node.bounds.height - 2.
        })
        .expect("a row is cut off")
        .clone();
    ui.click(&cut.id).unwrap();
    ui.expect_selected(&cut.id, true).unwrap();
    assert_eq!(ui.visible(&cut.id).unwrap().bounds, cut.bounds);
}

#[gpui::test]
fn a_submenu_works_from_the_keyboard_and_closes_like_its_menu(cx: &mut TestAppContext) {
    const ITEM: &str = "menu.view.right-pane";
    const CHOICES: &str = "menu.view.right-pane.";
    let packages = sample_packages();
    let mut driver = Headless::launch(cx, demo_platform(packages.path(), None));
    let mut ui = Ui::new(&mut driver);
    ui.click(SOURCE_AUTH).unwrap();
    ui.press("ctrl-f").unwrap();
    ui.expect_focused("doc.filter").unwrap();
    let open = |ui: &mut Ui<'_>| {
        ui.click("menu.view").unwrap();
        ui.click(ITEM).unwrap();
        ui.expect_present(&format!("{CHOICES}none")).unwrap();
    };

    // Escape closes the submenu and then its menu.
    open(&mut ui);
    ui.press("escape").unwrap();
    ui.expect_count(CHOICES, 0).unwrap();
    ui.expect_present(ITEM).unwrap();
    ui.press("escape").unwrap();
    ui.expect_absent(ITEM).unwrap();
    ui.expect_focused("doc.filter").unwrap();

    // A click elsewhere closes both.
    open(&mut ui);
    let rows = ui.window_size().unwrap();
    ui.drag((rows.0 - 40., 300.), (rows.0 - 40., 300.)).unwrap();
    ui.expect_count(ITEM, 0).unwrap();
    ui.expect_absent("dock.right").unwrap();

    // The arrow keys go from None to the first view.
    ui.click("doc.filter").unwrap();
    open(&mut ui);
    ui.press("down").unwrap();
    ui.press("down").unwrap();
    ui.press("enter").unwrap();
    ui.expect_count(ITEM, 0).unwrap();
    ui.expect_selected("dock.right.tab.output", true).unwrap();
    ui.expect_focused("doc.filter").unwrap();
}

#[gpui::test]
fn a_table_stacks_its_cells_in_a_narrow_dock(cx: &mut TestAppContext) {
    let platform = Platform::builder().module(SidebarPlugin).build();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    let resize = |ui: &mut Ui<'_>, by: f32| {
        let dock = ui.visible("dock.right").unwrap().bounds;
        let edge = (dock.x, dock.y + dock.height / 2.);
        ui.drag(edge, (edge.0 - by, edge.1)).unwrap();
        ui.expect_extent("dock.right", false, dock.width + by)
            .unwrap();
    };
    for view in ["table", "grid"] {
        scenarios::choose_right_pane(&mut ui, &format!("test.{view}")).unwrap();
        let (cells, rows) = (
            format!("view.test.{view}.stacked."),
            format!("view.test.{view}.row."),
        );
        let snapshot = ui.expect_count(&cells, 2).unwrap();
        let dock = snapshot.find("dock.right").unwrap().bounds;
        for (index, message) in ["mismatched types", "unresolved module"].iter().enumerate() {
            let top = snapshot.find(&format!("{cells}{index}")).unwrap();
            assert_eq!(top.label, *message);
            assert!(top.bounds.width > dock.width - 20., "{top:?} in {dock:?}");
            assert_eq!(top.visible, Some(top.bounds));
            let row = snapshot.find(&format!("{rows}{index}")).unwrap();
            assert!(row.bounds.height > 2. * top.bounds.height, "{row:?}");
        }
        ui.click(&format!("{rows}0")).unwrap();
        ui.expect_selected(&format!("{rows}0"), true).unwrap();
        ui.click(&format!("{rows}1")).unwrap();
        ui.expect_selected(&format!("{rows}1"), true).unwrap();

        resize(&mut ui, 160.);
        ui.expect_count(&cells, 0).unwrap();
        let wide = ui.visible(&format!("{rows}1")).unwrap();
        assert!(wide.selected && wide.bounds.height < 40., "{wide:?}");
        resize(&mut ui, -160.);
        ui.expect_count(&cells, 2).unwrap();
    }
    // The component's keyboard control works on stacked rows too.
    ui.press("up").unwrap();
    ui.expect_selected("view.test.grid.row.0", true).unwrap();
}

#[gpui::test]
fn source_gutter_toggles_with_pointer_input_and_tracks_undo(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("sample.txt");
    fs::write(&source, "original\n").unwrap();
    let packages = sample_packages();
    let mut platform = demo_platform(packages.path(), None);
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        source.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();

    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.source", "original").unwrap();
    scenarios::prepare_gutter_marks(&mut ui).unwrap();
    scenarios::exercise_gutter_marks(&mut ui).unwrap();
}

#[gpui::test]
fn gutter_marks_survive_undoing_a_long_typing_run(cx: &mut TestAppContext) {
    undo_gutter_edit_run(cx, "x", "");
}

#[gpui::test]
fn gutter_marks_survive_undoing_a_long_backspace_run(cx: &mut TestAppContext) {
    undo_gutter_edit_run(cx, "backspace", &"x".repeat(1000));
}

#[gpui::test]
fn gutter_marks_survive_undoing_a_long_forward_delete_run(cx: &mut TestAppContext) {
    undo_gutter_edit_run(cx, "delete", &"x".repeat(1000));
}

fn undo_gutter_edit_run(cx: &mut TestAppContext, key: &str, initial_tail: &str) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("sample.txt");
    fs::write(&source, format!("alpha\nbeta\nTAIL{initial_tail}")).unwrap();
    let packages = sample_packages();
    let mut platform = demo_platform(packages.path(), None);
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        source.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();

    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.click("doc.gutter.1").unwrap();
    ui.click("doc.gutter.2").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("down").unwrap();
    ui.press("home").unwrap();
    ui.press("backspace").unwrap();
    scenarios::expect_document(&mut ui, &format!("alphabeta\nTAIL{initial_tail}")).unwrap();

    for _ in 0..6 {
        ui.press("shift-right").unwrap();
    }
    ui.type_text("X").unwrap();
    ui.press("ctrl-end").unwrap();

    if key == "delete" {
        ui.press("home").unwrap();
        for _ in 0..4 {
            ui.press("right").unwrap();
        }
    }
    let keystroke = Keystroke {
        modifiers: Modifiers::default(),
        key: key.into(),
        key_char: (key == "x").then(|| key.into()),
    };
    for _ in 0..1000 {
        driver
            .cx
            .dispatch_keystroke(driver.window, keystroke.clone());
    }
    driver.cx.run_until_parked();
    let mut ui = Ui::new(&mut driver);
    let edited_tail = if key == "x" {
        "x".repeat(1000)
    } else {
        String::new()
    };
    scenarios::expect_document(&mut ui, &format!("Xeta\nTAIL{edited_tail}")).unwrap();
    ui.press("ctrl-z").unwrap();
    scenarios::expect_document(&mut ui, &format!("Xeta\nTAIL{initial_tail}")).unwrap();
    ui.press("ctrl-z").unwrap();
    scenarios::expect_document(&mut ui, &format!("alphabeta\nTAIL{initial_tail}")).unwrap();
    ui.expect_selected("doc.gutter.1", true).unwrap();
    ui.expect_selected("doc.gutter.2", false).unwrap();
    ui.press("ctrl-z").unwrap();
    scenarios::expect_document(&mut ui, &format!("alpha\nbeta\nTAIL{initial_tail}")).unwrap();
    ui.expect_selected("doc.gutter.1", true).unwrap();
    ui.expect_selected("doc.gutter.2", true).unwrap();
}

#[gpui::test]
fn system_folder_prompt_survives_background_work_before_layout(cx: &mut TestAppContext) {
    let packages = sample_packages();
    let platform = demo_platform(packages.path(), None);
    let inbox = platform.services().inbox().clone();
    let mut driver = Headless::launch(cx, platform);
    Ui::new(&mut driver).click("menu.file").unwrap();
    let snapshot = driver.snapshot().unwrap();
    let (x, y) = snapshot
        .find("menu.file.open-folder")
        .unwrap()
        .visible
        .unwrap()
        .center();
    let position = point(px(x), px(y));
    driver.events().simulate_event(MouseMoveEvent {
        position,
        pressed_button: None,
        modifiers: Modifiers::default(),
    });
    driver.events().simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    inbox.try_post(Box::new(|_| {})).unwrap();
    driver.events().simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::default(),
        click_count: 1,
    });
    driver.frame();
    assert!(driver.cx.did_prompt_for_paths());
    driver.cx.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files && !options.multiple);
        None
    });
    driver.frame();
}

#[gpui::test]
fn queued_work_yields_to_pointer_and_keyboard_input(cx: &mut TestAppContext) {
    use retrowork_platform::INBOX_CAPACITY;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let packages = sample_packages();
    let platform = demo_platform(packages.path(), None);
    let inbox = platform.services().inbox().clone();
    let mut driver = Headless::launch(cx, platform);
    let completed = Arc::new(AtomicUsize::new(0));
    let enqueue = |count| {
        for _ in 0..count {
            let completed = completed.clone();
            inbox
                .try_post(Box::new(move |_| {
                    completed.fetch_add(1, Ordering::SeqCst);
                }))
                .unwrap();
        }
    };
    enqueue(INBOX_CAPACITY);
    driver.cx.run_until_parked();
    assert!((1..=32).contains(&completed.load(Ordering::SeqCst)));
    Ui::new(&mut driver).click(SOURCE_AUTH).unwrap();
    assert!(completed.load(Ordering::SeqCst) < INBOX_CAPACITY);
    assert!(driver.cx.read(|cx| {
        driver
            .workbench
            .read(cx)
            .platform()
            .shell()
            .active_document()
            .is_some()
    }));

    let before = completed.load(Ordering::SeqCst);
    enqueue(before);
    Ui::new(&mut driver).press("ctrl-f").unwrap();
    assert!(completed.load(Ordering::SeqCst) < INBOX_CAPACITY + before);
    Ui::new(&mut driver).type_text("level:warn").unwrap();
    Ui::new(&mut driver)
        .expect_text("doc.summary", "2 of 12 records")
        .unwrap();
    for _ in 0..INBOX_CAPACITY {
        if completed.load(Ordering::SeqCst) == INBOX_CAPACITY + before {
            break;
        }
        driver.frame();
    }
    assert_eq!(completed.load(Ordering::SeqCst), INBOX_CAPACITY + before);
}

#[gpui::test]
fn session_is_restored_into_the_window_after_a_restart(cx: &mut TestAppContext) {
    // This test includes real filesystem I/O and its worker-thread wakeups.
    cx.background_executor.allow_parking();
    let packages = sample_packages();
    let state = tempfile::tempdir().unwrap();
    {
        let mut first = Headless::launch(cx, demo_platform(packages.path(), Some(state.path())));
        let mut ui = Ui::new(&mut first);
        ui.click(SOURCE_AUTH).unwrap();
        ui.click(scenarios::SOURCE_API).unwrap();
        ui.click(TAB_AUTH).unwrap();
        ui.press("ctrl-f").unwrap();
        ui.type_text("level:warn").unwrap();
        ui.expect_text("doc.summary", "2 of 12 records").unwrap();
        ui.click(scenarios::BOTTOM_STATISTICS).unwrap();
        ui.expect_selected(scenarios::BOTTOM_STATISTICS, true)
            .unwrap();
        scenarios::arrange_docks(&mut ui).unwrap();
        scenarios::arrange_groups(&mut ui).unwrap();
        let persistence = first.cx.read(|cx| {
            first
                .workbench
                .read(cx)
                .platform()
                .begin_shutdown()
                .unwrap()
        });
        persistence.shutdown(Duration::from_secs(2)).unwrap();
        first
            .cx
            .update_window(first.window, |_, window, _| window.remove_window())
            .unwrap();
    }

    // A second application instance over the same state directory.
    let mut second = Headless::launch(cx, demo_platform(packages.path(), Some(state.path())));
    let mut ui = Ui::new(&mut second);
    ui.expect_selected(TAB_AUTH, true).unwrap();
    ui.expect_selected(TAB_API, false).unwrap();
    ui.expect_text("doc.filter", "level:warn").unwrap();
    ui.expect_text("doc.summary", "2 of 12 records").unwrap();
    ui.expect_count("doc.row.", 2).unwrap();
    ui.expect_selected(scenarios::BOTTOM_STATISTICS, true)
        .unwrap();
    ui.expect_text("status.message", "Restored 2 documents")
        .unwrap();
    scenarios::expect_arranged_docks(&mut ui).unwrap();
    scenarios::expect_arranged_groups(&mut ui).unwrap();
    // The other document kept its own, empty filter.
    ui.click(TAB_API).unwrap();
    ui.expect_text("doc.filter", "").unwrap();
    ui.expect_text("doc.summary", "15 records").unwrap();
}

#[gpui::test]
fn exit_shortcut_requests_quit(cx: &mut TestAppContext) {
    let packages = sample_packages();
    let mut driver = Headless::launch(cx, demo_platform(packages.path(), None));
    let quit_requested = |driver: &Headless| {
        let workbench = driver.workbench.clone();
        driver
            .cx
            .read(|cx| workbench.read(cx).platform().shell().quit_requested())
    };
    assert!(!quit_requested(&driver));
    driver.key("ctrl-q").unwrap();
    assert!(quit_requested(&driver));
}

/// The status while a quit waits for persistence or cleanup.
const SHUTTING_DOWN: &str = "Finishing shutdown; quit again to exit without waiting";

/// A window whose session saves wait while the returned flag is set, as on a
/// stalled disk, and the file they write.
fn held_window(
    cx: &mut TestAppContext,
    folder: &Path,
) -> (Headless, Arc<AtomicBool>, std::path::PathBuf) {
    let file = folder.join("state.json");
    let held = Arc::new(AtomicBool::new(false));
    let waits = Arc::clone(&held);
    let store = StateStore::new(&file).before_save(move || {
        while waits.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let platform = Platform::builder().state_store(store).build();
    (Headless::launch(cx, platform), held, file)
}

/// Changes the session while saves are held, quits with `input` and checks
/// that the window says it is saving and keeps waiting. Returns the trace
/// mark taken before the quit.
fn quit_while_saves_are_held(
    window: &mut Headless,
    held: &AtomicBool,
    input: impl FnOnce(&mut Headless),
) -> u64 {
    held.store(true, Ordering::Release);
    Ui::new(window).press("ctrl-b").unwrap();
    let mark = Ui::new(window).trace_mark().unwrap();
    input(window);
    let mut ui = Ui::new(window);
    ui.expect_text("status.message", SHUTTING_DOWN).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    ui.expect_no_trace(mark, "workbench.quit").unwrap();
    mark
}

#[gpui::test]
fn a_quit_waits_for_a_slow_save_and_keeps_the_latest_session(cx: &mut TestAppContext) {
    // The save and the wait for it run on their own threads.
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let (mut window, held, file) = held_window(cx, folder.path());
    let mark = quit_while_saves_are_held(&mut window, &held, |window| {
        window.key("ctrl-q").unwrap();
    });
    held.store(false, Ordering::Release);
    Ui::new(&mut window)
        .expect_trace(mark, &[("workbench.quit", "finished")])
        .unwrap();
    let LoadOutcome::Loaded(state) = StateStore::new(&file).load().unwrap() else {
        panic!("no session was saved");
    };
    assert_eq!(state.layout.unwrap()["left"]["visible"], false);
}

#[derive(Clone)]
struct HeldCleanup(Rc<std::cell::RefCell<Option<retrowork_platform::ShutdownWorker>>>);

impl retrowork_platform::ModuleResource for HeldCleanup {
    fn shutdown(&self) {
        drop(self.begin_shutdown());
    }

    fn begin_shutdown(&self) -> Option<retrowork_platform::ShutdownWorker> {
        self.0.take()
    }
}

impl Module for HeldCleanup {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(
            "test.cleanup",
            "Cleanup fixture",
            semver::Version::new(0, 1, 0),
        )
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.manage(Rc::new(self.clone()));
        Ok(())
    }
}

#[gpui::test]
fn normal_exit_waits_for_module_cleanup_with_or_without_persistence(cx: &mut TestAppContext) {
    use std::{cell::RefCell, sync::mpsc, thread};

    cx.background_executor.allow_parking();
    for persist in [true, false] {
        let folder = tempfile::tempdir().unwrap();
        let state = folder.path().join("state.json");
        let directory = tempfile::tempdir_in(folder.path()).unwrap();
        let artifact = directory.path().join("cargo-output");
        fs::write(&artifact, "cached output").unwrap();
        let (release, wait) = mpsc::channel();
        let worker = thread::spawn(move || {
            let _ = wait.recv();
            directory.close().unwrap();
        });
        let cleanup = HeldCleanup(Rc::new(RefCell::new(Some(worker.into()))));
        let mut builder = Platform::builder().module(cleanup.clone());
        if persist {
            builder = builder.state_store(StateStore::new(&state));
        }
        let mut window = Headless::launch(cx, builder.build());
        let persistence = window
            .cx
            .read(|cx| window.workbench.read(cx).platform().persistence());
        let mut ui = Ui::new(&mut window);
        ui.press("ctrl-b").unwrap();
        let mark = ui.trace_mark().unwrap();
        ui.click("menu.file").unwrap();
        ui.click("menu.file.exit").unwrap();
        ui.expect_text("status.message", SHUTTING_DOWN).unwrap();
        assert!(
            cleanup.0.borrow().is_none(),
            "Exit took ownership of cleanup"
        );
        if let Some(writer) = persistence {
            writer.flush(Duration::from_secs(2)).unwrap();
            let LoadOutcome::Loaded(state) = StateStore::new(&state).load().unwrap() else {
                panic!("no session was saved");
            };
            assert_eq!(state.layout.unwrap()["left"]["visible"], false);
        }
        ui.expect_no_trace(mark, "workbench.quit").unwrap();
        assert!(artifact.is_file());
        release.send(()).unwrap();
        ui.expect_trace(mark, &[("workbench.quit", "finished")])
            .unwrap();
        assert!(!artifact.exists());
    }
}

#[gpui::test]
fn quit_shows_the_pending_save_failure_before_the_window_exits(cx: &mut TestAppContext) {
    use retrowork_platform::ShutdownWorker;
    use std::{cell::RefCell, sync::mpsc, thread};

    const ERROR: &str = "Could not save arguments for slow: project.toml is read-only.";
    cx.background_executor.allow_parking();
    let (release, wait) = mpsc::channel();
    let worker = thread::spawn(move || {
        let _ = wait.recv();
        Err(ERROR.to_owned())
    });
    let cleanup = HeldCleanup(Rc::new(RefCell::new(Some(ShutdownWorker::Fallible(
        worker,
    )))));
    let mut window = Headless::launch(cx, Platform::builder().module(cleanup).build());
    let mark = {
        let mut ui = Ui::new(&mut window);
        let mark = ui.trace_mark().unwrap();
        ui.click("menu.file").unwrap();
        ui.click("menu.file.exit").unwrap();
        ui.expect_text("status.message", SHUTTING_DOWN).unwrap();
        mark
    };
    release.send(()).unwrap();
    Ui::new(&mut window)
        .expect_text("dialog.quit-error.message", ERROR)
        .unwrap();
    assert!(
        !window.events().simulate_close(),
        "the error must stay visible"
    );
    let mut ui = Ui::new(&mut window);
    ui.expect_no_trace(mark, "workbench.quit").unwrap();
    ui.click("dialog.quit-error.exit").unwrap();
    ui.expect_trace(mark, &[("workbench.quit", "incomplete")])
        .unwrap();
}

/// A way the user asks the window to quit.
type Quit = fn(&mut Headless);

#[gpui::test]
fn quitting_again_ends_the_wait_for_a_stalled_save(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let shortcut: Quit = |window| window.key("ctrl-q").unwrap();
    let menu: Quit = |window| {
        let mut ui = Ui::new(window);
        ui.click("menu.file").unwrap();
        ui.click("menu.file.exit").unwrap();
    };
    let close_button: Quit = |window| {
        assert!(!window.events().simulate_close(), "the window must stay");
        window.frame();
    };
    for (first, second) in [
        (shortcut, menu),
        (menu, close_button),
        (close_button, shortcut),
    ] {
        let folder = tempfile::tempdir().unwrap();
        let (mut window, held, _) = held_window(cx, folder.path());
        // Without a second request the wait goes on; the helper checks that.
        let mark = quit_while_saves_are_held(&mut window, &held, first);
        second(&mut window);
        Ui::new(&mut window)
            .expect_trace(mark, &[("workbench.quit", "without waiting")])
            .unwrap();
        // Lets the held save and its waiting thread finish.
        held.store(false, Ordering::Release);
    }
}

#[gpui::test]
fn quitting_again_keeps_the_window_open_during_a_plugin_launch(cx: &mut TestAppContext) {
    use retrowork_platform::ShutdownWorker;
    use std::{cell::RefCell, sync::mpsc, thread};

    cx.background_executor.allow_parking();
    let launching = Arc::new(AtomicBool::new(true));
    let (release, wait) = mpsc::channel();
    let worker = thread::spawn(move || {
        let _ = wait.recv_timeout(Duration::from_secs(10));
    });
    let cleanup = HeldCleanup(Rc::new(RefCell::new(Some(ShutdownWorker::Process {
        worker,
        launching: Arc::clone(&launching),
    }))));
    let mut window = Headless::launch(cx, Platform::builder().module(cleanup).build());
    let mut ui = Ui::new(&mut window);
    let mark = ui.trace_mark().unwrap();
    ui.press("ctrl-q").unwrap();
    ui.expect_text("status.message", SHUTTING_DOWN).unwrap();
    ui.press("ctrl-q").unwrap();
    ui.expect_text("status.message", "Stopping a launching plugin before exit")
        .unwrap();
    ui.expect_no_trace(mark, "workbench.quit").unwrap();

    launching.store(false, Ordering::SeqCst);
    window
        .cx
        .executor()
        .advance_clock(Duration::from_millis(100));
    let mut ui = Ui::new(&mut window);
    ui.expect_text("status.message", SHUTTING_DOWN).unwrap();
    ui.expect_no_trace(mark, "workbench.quit").unwrap();
    release.send(()).unwrap();
    ui.expect_trace(mark, &[("workbench.quit", "finished")])
        .unwrap();
}

// ---------------------------------------------------------------------------
// Negative controls: the scenarios must fail when something is broken.
// ---------------------------------------------------------------------------

fn expect_failure(result: Outcome, expected: &str) {
    match result {
        Ok(()) => panic!("the scenario passed although the wiring was broken"),
        Err(error) => assert!(
            error.contains(expected),
            "the scenario failed, but not where expected ({expected:?}):\n{error}"
        ),
    }
}

#[gpui::test]
fn broken_pointer_delivery_fails_the_pointer_scenarios(cx: &mut TestAppContext) {
    let packages = sample_packages();
    let patience = Duration::from_millis(20);
    for (fault, scenario, expected) in [
        (
            Fault::DropPointer,
            "tree-selection-opens-log",
            "`doc.tab.logs.source:auth` selected = true",
        ),
        (
            // 40 px lower is another tree row: the wrong log opens.
            Fault::MisaimPointer { dx: 0., dy: 40. },
            "tree-selection-opens-log",
            "`doc.tab.logs.source:auth` selected = true",
        ),
        (
            Fault::DropPointer,
            "menu-by-pointer",
            "`menu.help` selected = true",
        ),
        (Fault::DropPointer, "record-detail", "selected = true"),
        (
            Fault::DropPointer,
            "dock-layout-controls",
            "`dock.left` to be 350 wide",
        ),
        (
            // 60 px inside the documents is not the divider.
            Fault::MisaimPointer { dx: 60., dy: 0. },
            "dock-layout-controls",
            "`dock.left` to be 350 wide",
        ),
        (
            Fault::DropPointer,
            "side-panes",
            "`dock.left-lower` to be 300 high",
        ),
        (
            // 40 px lower is inside Outline, below its divider and tab.
            Fault::MisaimPointer { dx: 0., dy: 40. },
            "side-panes",
            "`dock.left-lower` to be 300 high",
        ),
    ] {
        let mut driver = Headless::launch(cx, demo_platform(packages.path(), None));
        let mut broken = Sabotage::new(&mut driver, fault, patience);
        expect_failure(run(scenario, &mut broken), expected);
    }
}

#[gpui::test]
fn broken_keyboard_delivery_fails_the_keyboard_scenarios(cx: &mut TestAppContext) {
    let packages = sample_packages();
    let patience = Duration::from_millis(20);
    for (scenario, expected) in [
        ("filter-by-keyboard", "`doc.filter` to have keyboard focus"),
        (
            "project-open-and-browse",
            "timed out waiting for `view.projects.tree.node.p1/unit:app` or an open failure",
        ),
        (
            "toolbar-and-shortcut-run-plugin-command",
            "`view.output.empty` to be present",
        ),
        ("command-error-is-visible", "`status.message` to read"),
        (
            "declarative-package-contributions",
            "level:warn level:error",
        ),
        ("dock-layout-controls", "`dock.left` to be absent"),
    ] {
        let mut driver = Headless::launch(cx, demo_platform(packages.path(), None));
        let mut broken = Sabotage::new(&mut driver, Fault::DropKeyboard, patience);
        let cargo_wait = Duration::from_secs(600);
        assert_eq!(broken.extended_patience(cargo_wait), cargo_wait);
        expect_failure(run(scenario, &mut broken), expected);
        assert_eq!(broken.extended_patience(cargo_wait), patience);
    }
}

/// Stands in for the Log Statistics module with selectable defects.
struct Impostor {
    handler_does_nothing: bool,
    shortcut_runs_other_command: bool,
}

struct NoStatistics;
impl ViewProvider for NoStatistics {
    fn content(&self, _: &Shell) -> ViewContent {
        ViewContent::Properties(PropertyModel::default())
    }
}

impl Module for Impostor {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(
            retrowork_log_stats::MODULE_ID,
            "Impostor",
            semver::Version::new(0, 1, 0),
        )
        .depends_on(Dependency::literal(retrowork_logs::MODULE_ID, "^0.1"))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let command = CommandId::literal(retrowork_log_stats::COMMAND_SUMMARIZE);
        cx.view(
            ViewId::literal(retrowork_log_stats::VIEW_STATISTICS),
            "Statistics",
            ViewLocation::Bottom,
            20,
            Rc::new(NoStatistics),
        )?;
        let handler_does_nothing = self.handler_does_nothing;
        cx.command(command.clone(), "Summarize Levels", move |cx| {
            if handler_does_nothing {
                return Ok(());
            }
            let output = cx.shell.output();
            for line in [
                "Summary of auth.log: 12 of 12 records shown",
                "  Levels: ERROR 3, WARN 2, INFO 6, DEBUG 1",
                "  auth.session: 6",
            ] {
                output.append(line, Tone::Normal);
            }
            cx.shell.show_view(ViewId::literal(VIEW_OUTPUT));
            cx.shell.set_status("Summarized 12 records of auth.log");
            Ok(())
        })?;
        cx.menu_item(
            MenuId::literal(MENU_TOOLS),
            "summarize-levels",
            "Summarize Levels",
            command.clone(),
            None,
            10,
        )?;
        cx.toolbar_item(
            "logstats.summarize",
            "Summarize",
            None,
            command.clone(),
            None,
            30,
        )?;
        let bound = if self.shortcut_runs_other_command {
            CommandId::literal(COMMAND_CLEAR_OUTPUT)
        } else {
            command
        };
        cx.key_binding("ctrl-shift-m", bound, None)
    }
}

fn platform_with(stats: Option<Impostor>, packages: &Path) -> Platform {
    let mut builder = Platform::builder().module(LogsModule);
    if let Some(stats) = stats {
        builder = builder.module(stats);
    }
    builder
        .module(Package::load(&packages.join("sample-workspace")).unwrap())
        .build()
}

#[gpui::test]
fn miswired_plugin_command_fails_the_plugin_scenario(cx: &mut TestAppContext) {
    let packages = sample_packages();
    let scenario = "toolbar-and-shortcut-run-plugin-command";

    // Control of the control: a faithful stand-in passes, so the failures
    // below are caused by the defects and nothing else.
    let faithful = Impostor {
        handler_does_nothing: false,
        shortcut_runs_other_command: false,
    };
    let mut driver = Headless::launch(cx, platform_with(Some(faithful), packages.path()));
    run(scenario, &mut driver).expect("a faithful stand-in passes");

    for (stats, expected) in [
        // The plugin is not installed at all.
        (None, "`dock.bottom.tab.logstats.statistics` to be visible"),
        // The toolbar button is wired to a handler that does nothing.
        (
            Some(Impostor {
                handler_does_nothing: true,
                shortcut_runs_other_command: false,
            }),
            "`dock.bottom.tab.output` selected = true",
        ),
        // The shortcut is bound to a different command.
        (
            Some(Impostor {
                handler_does_nothing: false,
                shortcut_runs_other_command: true,
            }),
            "an Output line containing \"Summary of auth.log",
        ),
    ] {
        let mut driver = Headless::launch(cx, platform_with(stats, packages.path()));
        expect_failure(run(scenario, &mut driver), expected);
    }
}

#[gpui::test]
fn package_without_its_menu_items_fails_the_package_scenario(cx: &mut TestAppContext) {
    let packages = sample_packages();
    let manifest = packages.path().join("sample-workspace/package.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    let cut = text.find("[[menu-item]]").unwrap();
    fs::write(&manifest, &text[..cut]).unwrap();

    let mut driver = Headless::launch(cx, demo_platform(packages.path(), None));
    expect_failure(
        run("declarative-package-contributions", &mut driver),
        "`menu.filters.errors-only` to be present",
    );
}

#[gpui::test]
fn native_views_must_observe_declared_controls_without_duplicate_ids(cx: &mut TestAppContext) {
    use gpui::{IntoElement, ParentElement, Styled};
    use retrowork_platform::{NativeModel, NativeProvider};
    use retrowork_workbench::{
        semantics::{Control, Role},
        views::{ViewContext, ViewRenderer, ViewRenderers, WorkbenchModule},
    };
    #[derive(Clone, Debug, PartialEq)]
    struct Model;
    impl NativeModel for Model {
        type Event = ();
    }
    struct Provider;
    impl NativeProvider for Provider {
        type Model = Model;
        fn model(&self, _: &Shell) -> Model {
            Model
        }
        fn handle_native(
            &self,
            _: &(),
            _: &mut retrowork_platform::CommandContext<'_>,
        ) -> Result<(), retrowork_platform::CommandError> {
            Ok(())
        }
    }
    struct Renderer(bool);
    impl ViewRenderer for Renderer {
        type Model = Model;
        fn controls(&self) -> &'static [&'static str] {
            &["button"]
        }
        fn render(&self, _: &Model, context: &mut ViewContext<'_, ()>) -> gpui::AnyElement {
            let mut element = gpui::div().relative().child("Button");
            if self.0 {
                element = element
                    .child(context.observe(Control::new("button", Role::Button, "Button")))
                    .child(context.observe(Control::new("button", Role::Button, "Button")));
            }
            element.into_any_element()
        }
    }
    struct Plugin(bool);
    impl Module for Plugin {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled(
                "test.observation",
                "Observation",
                semver::Version::new(1, 0, 0),
            )
            .depends_on(Dependency::literal(
                retrowork_workbench::views::MODULE_ID,
                "^0.1",
            ))
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.require_service::<ViewRenderers>()?
                .register(cx, Renderer(self.0))?;
            cx.view(
                ViewId::literal("test.observation"),
                "Observation",
                ViewLocation::Bottom,
                -100,
                Rc::new(Provider),
            )
        }
    }
    for (duplicate, expected) in [
        (false, "missing observed control"),
        (true, "duplicate element id"),
    ] {
        let platform = Platform::builder()
            .module(WorkbenchModule)
            .module(Plugin(duplicate))
            .build();
        let mut driver = Headless::launch(cx, platform);
        let error = driver.snapshot().unwrap_err();
        assert!(error.contains(expected), "{error}");
    }
}

#[gpui::test]
fn system_folder_cancellation_restores_shortcuts(cx: &mut TestAppContext) {
    let packages = sample_packages();
    let mut driver = Headless::launch(cx, demo_platform(packages.path(), None));
    for _ in 0..2 {
        Ui::new(&mut driver).press("ctrl-o").unwrap();
        assert!(driver.cx.did_prompt_for_paths());
        driver.cx.simulate_path_prompt_response(|options| {
            assert!(options.directories && !options.files && !options.multiple);
            assert_eq!(options.prompt.as_deref(), Some("Open"));
            None
        });
        driver.frame();
    }
}

#[gpui::test]
fn document_filter_submission_keeps_workbench_shortcuts_working(cx: &mut TestAppContext) {
    use retrowork_platform::{
        CommandContext, CommandError, DocumentFactory, DocumentKind, FilterModel, FocusTarget,
        OpenedDocument, TableModel, ViewEvent,
    };
    use std::cell::RefCell;

    #[derive(Clone, Default)]
    struct Filter(Rc<RefCell<String>>, bool);
    impl DocumentFactory for Filter {
        fn open(
            &self,
            resource: &str,
            _: &mut CommandContext<'_>,
        ) -> Result<OpenedDocument, CommandError> {
            Ok(OpenedDocument {
                title: "Filter".into(),
                provider: Rc::new(Self(self.0.clone(), resource == "result")),
            })
        }
    }
    impl ViewProvider for Filter {
        fn content(&self, _: &Shell) -> ViewContent {
            if self.1 {
                return ViewContent::Source(retrowork_platform::SourceModel {
                    editing: None,
                    text: std::sync::Arc::from(self.0.borrow().as_str()),
                    reveal: None,
                    message: String::new(),
                    language: None,
                    style: Default::default(),
                });
            }
            ViewContent::Table(TableModel {
                columns: vec![],
                rows: Rc::default(),
                selected: None,
                filter: Some(FilterModel {
                    text: self.0.borrow().clone(),
                    placeholder: "Query".into(),
                }),
                summary: String::new(),
            })
        }
        fn handle(
            &self,
            event: ViewEvent,
            cx: &mut CommandContext<'_>,
        ) -> Result<(), CommandError> {
            match event {
                ViewEvent::FilterChanged(text) => *self.0.borrow_mut() = text,
                ViewEvent::InputSubmitted(text) => {
                    cx.shell.set_status(format!("Submitted: {text}"));
                    cx.shell
                        .open_document(DocumentKind::literal("test.filter"), "result");
                }
                _ => {}
            }
            Ok(())
        }
    }
    struct Plugin;
    impl Module for Plugin {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled(
                "test.filter-submit",
                "Filter",
                semver::Version::new(0, 1, 0),
            )
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.document_factory(
                DocumentKind::literal("test.filter"),
                Rc::new(Filter::default()),
            )?;
            cx.command(CommandId::literal("test.open-filter"), "Filter", |cx| {
                cx.shell
                    .open_document(DocumentKind::literal("test.filter"), "filter");
                cx.shell.request_focus(FocusTarget::DocumentFilter);
                Ok(())
            })?;
            cx.key_binding("ctrl-p", CommandId::literal("test.open-filter"), None)
        }
    }
    let mut driver = Headless::launch(cx, Platform::builder().module(Plugin).build());
    let mut ui = Ui::new(&mut driver);
    ui.press("ctrl-p").unwrap();
    ui.expect_focused("doc.filter").unwrap();
    ui.type_text("query").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text_contains("status.message", "Submitted: query")
        .unwrap();
    ui.expect_text("doc.source", "query").unwrap();
    for _ in 0..2 {
        ui.press("ctrl-p").unwrap();
        ui.expect_focused("doc.filter").unwrap();
        ui.expect_text("doc.filter", "query").unwrap();
        ui.press("enter").unwrap();
        ui.expect_text("doc.source", "query").unwrap();
    }
}

#[gpui::test]
fn editing_preserves_undo_blocks_dirty_close_and_keeps_edits_through_disk_conflicts(
    cx: &mut TestAppContext,
) {
    use retrowork_platform::{
        DocumentFactory, DocumentKind, OpenedDocument, SourceModel, ViewEvent,
        document_file::{Disk, DocumentFile},
        document_session::{DocumentSession, SourceEvent},
    };
    #[derive(Clone)]
    struct Source(SourceModel);
    impl ViewProvider for Source {
        fn content(&self, _: &Shell) -> ViewContent {
            ViewContent::Source(self.0.clone())
        }
        fn can_close(&self) -> Result<(), retrowork_platform::CloseError> {
            self.0.editing.as_ref().unwrap().can_close()
        }
        fn handle(
            &self,
            event: ViewEvent,
            _: &mut retrowork_platform::CommandContext<'_>,
        ) -> Result<(), retrowork_platform::CommandError> {
            if let ViewEvent::Native(event) = event
                && let Some(SourceEvent::Edited(text)) = event.get::<SourceEvent>()
            {
                self.0.editing.as_ref().unwrap().edit(text.clone());
            }
            Ok(())
        }
    }
    impl DocumentFactory for Source {
        fn open(
            &self,
            _: &str,
            _: &mut retrowork_platform::CommandContext<'_>,
        ) -> Result<OpenedDocument, retrowork_platform::CommandError> {
            Ok(OpenedDocument {
                title: "Source".into(),
                provider: Rc::new(self.clone()),
            })
        }
    }
    struct Plugin(Source);
    impl Module for Plugin {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.editing", "Editing", semver::Version::new(0, 1, 0))
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.document_factory(
                DocumentKind::literal("test.source"),
                Rc::new(self.0.clone()),
            )?;
            cx.command(CommandId::literal("test.open-source"), "Source", |cx| {
                cx.shell
                    .open_document(DocumentKind::literal("test.source"), "source");
                Ok(())
            })?;
            cx.key_binding("ctrl-o", CommandId::literal("test.open-source"), None)?;
            cx.command(
                CommandId::literal("test.open-other"),
                "Other source",
                |cx| {
                    cx.shell
                        .open_document(DocumentKind::literal("test.source"), "other");
                    Ok(())
                },
            )?;
            cx.key_binding("ctrl-p", CommandId::literal("test.open-other"), None)
        }
    }
    for original in ["original", ""] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("source.txt");
        std::fs::write(&path, original).unwrap();
        let file = DocumentFile::open(path, 128).unwrap();
        let model = SourceModel {
            text: file.text(),
            editing: Some(DocumentSession::new(file)),
            reveal: Some(retrowork_platform::Reveal {
                point: retrowork_platform::TextPoint::new(1, 1),
                serial: 1,
            }),
            message: String::new(),
            language: None,
            style: Default::default(),
        };
        let mut driver = Headless::launch(
            cx,
            Platform::builder().module(Plugin(Source(model))).build(),
        );
        let mut ui = Ui::new(&mut driver);
        ui.press("ctrl-o").unwrap();
        ui.click("doc.source").unwrap();
        ui.press("ctrl-a").unwrap();
        ui.type_text("x").unwrap();
        ui.expect_text("doc.source", "x").unwrap();
        ui.expect_text("doc.save-state", "Modified").unwrap();
        ui.press("ctrl-w").unwrap();
        ui.expect_present("doc.source").unwrap();
        ui.expect_text_contains("status.message", "Unsaved changes")
            .unwrap();
        ui.expect_present("dialog.discard.cancel").unwrap();
        ui.click("doc.source").unwrap();
        ui.type_text("blocked").unwrap();
        ui.expect_text("doc.source", "x").unwrap();
        ui.press("escape").unwrap();
        ui.expect_absent("dialog.discard.cancel").unwrap();
        ui.press("ctrl-w").unwrap();
        ui.expect_present("dialog.discard.cancel").unwrap();
        ui.press("enter").unwrap();
        ui.expect_absent("dialog.discard.cancel").unwrap();
        ui.expect_text("doc.source", "x").unwrap();
        ui.press("ctrl-q").unwrap();
        ui.expect_present("doc.source").unwrap();
        ui.click("dialog.discard.cancel").unwrap();
        ui.expect_absent("dialog.discard.cancel").unwrap();
        ui.click("doc.source").unwrap();
        ui.press("ctrl-z").unwrap();
        ui.expect_text("doc.source", original).unwrap();
        ui.expect_text("doc.save-state", "Saved").unwrap();
        ui.press("ctrl-y").unwrap();
        ui.expect_text("doc.source", "x").unwrap();
        ui.press("ctrl-z").unwrap();
        ui.press("ctrl-w").unwrap();
        ui.expect_absent("doc.source").unwrap();
        ui.press("ctrl-o").unwrap();
        ui.click("doc.source").unwrap();
        ui.type_text("discard").unwrap();
        ui.press("ctrl-w").unwrap();
        ui.click("dialog.discard.confirm").unwrap();
        ui.expect_absent("doc.source").unwrap();
        ui.press("ctrl-o").unwrap();
        ui.press("ctrl-p").unwrap();
        ui.press("ctrl-q").unwrap();
        ui.click("dialog.discard.confirm").unwrap();
        ui.expect_absent("doc.tab.test.source:source").unwrap();
        ui.expect_present("doc.tab.test.source:other").unwrap();
        ui.click("dialog.discard.cancel").unwrap();
        ui.expect_absent("dialog.discard.cancel").unwrap();
        ui.expect_present("doc.tab.test.source:other").unwrap();
        assert_eq!(
            std::fs::read_to_string(directory.path().join("source.txt")).unwrap(),
            original
        );
    }

    // Another program changes the file while the buffer holds unsaved edits.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    std::fs::write(&path, "original").unwrap();
    let file = DocumentFile::open(&path, 128).unwrap();
    let session = DocumentSession::new(file);
    let model = SourceModel {
        text: "original".into(),
        editing: Some(session.clone()),
        reveal: Some(retrowork_platform::Reveal {
            point: retrowork_platform::TextPoint::new(1, 1),
            serial: 1,
        }),
        message: String::new(),
        language: None,
        style: Default::default(),
    };
    let mut driver = Headless::launch(
        cx,
        Platform::builder().module(Plugin(Source(model))).build(),
    );
    let mut ui = Ui::new(&mut driver);
    ui.press("ctrl-o").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-a").unwrap();
    ui.type_text("mine").unwrap();
    ui.expect_text("doc.save-state", "Modified").unwrap();
    std::fs::write(&path, "theirs").unwrap();
    let baseline = session
        .baseline()
        .load(std::sync::atomic::Ordering::Acquire);
    session.observe(Disk::read(&path, 128), baseline);
    ui.expect_text("doc.save-state", "Conflict: file changed on disk")
        .unwrap();
    ui.expect_text("doc.source", "mine").unwrap();
    ui.press("ctrl-w").unwrap();
    ui.expect_present("dialog.discard.cancel").unwrap();
    ui.press("escape").unwrap();
    std::fs::remove_file(&path).unwrap();
    let baseline = session
        .baseline()
        .load(std::sync::atomic::Ordering::Acquire);
    session.observe(Disk::read(&path, 128), baseline);
    ui.expect_text("doc.save-state", "Conflict: file deleted on disk")
        .unwrap();
    ui.expect_text("doc.source", "mine").unwrap();
    ui.checkpoint("conflict-keeps-edits").unwrap();
}

#[gpui::test]
fn save_picker_cancellation_and_response_keep_the_original_document_identity(
    cx: &mut TestAppContext,
) {
    use retrowork_platform::{
        DocumentFactory, DocumentKind, OpenedDocument, SavePathRequest, TextModel,
    };
    struct Provider;
    impl ViewProvider for Provider {
        fn content(&self, _: &Shell) -> ViewContent {
            ViewContent::Text(TextModel::default())
        }
    }
    impl DocumentFactory for Provider {
        fn open(
            &self,
            resource: &str,
            _: &mut retrowork_platform::CommandContext<'_>,
        ) -> Result<OpenedDocument, retrowork_platform::CommandError> {
            Ok(OpenedDocument {
                title: resource.into(),
                provider: Rc::new(Provider),
            })
        }
    }
    struct Plugin;
    impl Module for Plugin {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.picker", "Picker", semver::Version::new(0, 1, 0))
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.document_factory(DocumentKind::literal("test.file"), Rc::new(Provider))?;
            cx.command(CommandId::literal("test.open"), "Open", |cx| {
                cx.shell
                    .open_document(DocumentKind::literal("test.file"), "original");
                Ok(())
            })?;
            cx.key_binding("ctrl-o", CommandId::literal("test.open"), None)?;
            cx.command(CommandId::literal("test.save-as"), "Save As", |cx| {
                if let Some(args) = cx.args {
                    let id = serde_json::from_value(args["document"].clone()).unwrap();
                    let resource = cx.shell.document(id).unwrap().resource.clone();
                    cx.shell.set_status(format!(
                        "Chosen for {resource}: {}",
                        args["path"].as_str().unwrap()
                    ));
                } else {
                    cx.shell.choose_save_path(SavePathRequest {
                        document: cx.shell.active_document().unwrap().id,
                        directory: "/tmp".into(),
                        name: "copy.rs".into(),
                        command: CommandId::literal("test.save-as"),
                    });
                }
                Ok(())
            })?;
            cx.key_binding("ctrl-shift-s", CommandId::literal("test.save-as"), None)
        }
    }
    let platform = Platform::builder().module(Plugin).build();
    let inbox = platform.services().inbox().clone();
    let mut driver = Headless::launch(cx, platform);
    Ui::new(&mut driver).press("ctrl-o").unwrap();
    Ui::new(&mut driver).press("ctrl-shift-s").unwrap();
    assert!(driver.cx.did_prompt_for_new_path());
    driver.cx.simulate_new_path_selection(|_| None);
    driver.frame();
    assert!(
        !driver
            .snapshot()
            .unwrap()
            .text("status.message")
            .unwrap_or_default()
            .starts_with("Chosen")
    );
    Ui::new(&mut driver).press("ctrl-shift-s").unwrap();
    inbox
        .try_post(Box::new(|cx| {
            cx.shell
                .open_document(DocumentKind::literal("test.file"), "other")
        }))
        .unwrap();
    driver.frame();
    driver.cx.simulate_new_path_selection(|directory| {
        assert_eq!(directory, Path::new("/tmp"));
        Some(directory.join("copy.rs"))
    });
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("status.message", "Chosen for original: copy.rs")
        .unwrap();
    ui.expect_tooltip("status.message", "Chosen for original: /tmp/copy.rs")
        .unwrap();
}

#[gpui::test]
fn a_menu_item_contributed_for_the_earlier_save_command_still_saves(cx: &mut TestAppContext) {
    /// A plugin written when Save belonged to Projects, naming its command id.
    struct Plugin;
    impl Module for Plugin {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled(
                "test.legacy-save",
                "Legacy Save",
                semver::Version::new(1, 0, 0),
            )
            .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.menu_item(
                MenuId::literal(retrowork_platform::core::MENU_FILE),
                "legacy-save",
                "Save (Plugin)",
                CommandId::literal("projects.save"),
                None,
                100,
            )
        }
    }
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.rs");
    fs::write(&path, "original").unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(Plugin)
        .build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal("projects.source"),
        path.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.source", "original").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-a").unwrap();
    ui.type_text("saved through the plugin").unwrap();
    ui.expect_text("doc.save-state", "Modified").unwrap();
    ui.click("menu.file").unwrap();
    ui.click("menu.file.legacy-save").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "saved through the plugin"
    );
}

#[gpui::test]
fn rust_sources_highlight_while_typing_incomplete_code_and_unicode(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let notes = directory.path().join("notes.txt");
    let main = directory.path().join("main.rs");
    // Larger than the editor parses on the UI thread, so every change leaves
    // a background parse pending. GPUI's test clock never lets that parse
    // finish here: typed text appearing proves input does not wait for it.
    let large = "fn item() -> u32 { 1 }\n".repeat(12_000);
    fs::write(&notes, "fn main() {}\n").unwrap();
    fs::write(&main, &large).unwrap();
    let mut platform = build_platform(&Options::default());
    for path in [&notes, &main] {
        platform.shell_mut().open_document(
            retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
            path.to_str().unwrap(),
        );
        platform.flush_requests().unwrap();
    }
    let notes_tab = format!("doc.tab.projects.source:{}", notes.display());
    let main_tab = format!("doc.tab.projects.source:{}", main.display());
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.source", "fn item() -> u32 { 1 }")
        .unwrap();
    ui.expect_text("doc.language", "rust").unwrap();
    ui.expect_text_contains("doc.position", "· rust").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-end").unwrap();
    ui.type_text("fn é日本 { let s = 1").unwrap();
    ui.expect_text_contains("doc.source", "fn é日本 { let s = 1")
        .unwrap();
    ui.expect_text("doc.save-state", "Modified").unwrap();
    ui.expect_text_contains("doc.position", "Ln 12001,")
        .unwrap();
    ui.press("ctrl-home").unwrap();
    ui.type_text("// ü ").unwrap();
    ui.expect_text("doc.source", "// ü fn item() -> u32 { 1 }")
        .unwrap();
    ui.expect_text("doc.language", "rust").unwrap();

    ui.click(&notes_tab).unwrap();
    ui.expect_text("doc.source", "fn main() {}").unwrap();
    ui.expect_text("doc.language", "").unwrap();
    ui.wait_for("plain text without a language", |snapshot| {
        snapshot
            .text("doc.position")
            .is_some_and(|status| !status.contains("rust"))
    })
    .unwrap();
    ui.click(&main_tab).unwrap();
    ui.expect_text("doc.language", "rust").unwrap();
    ui.press("ctrl-w").unwrap();
    ui.click("dialog.discard.confirm").unwrap();
    ui.expect_absent(&main_tab).unwrap();
    ui.expect_text("doc.language", "").unwrap();
    assert_eq!(fs::read_to_string(&main).unwrap(), large);
}

#[gpui::test]
fn save_all_operates_background_source_tabs_without_switching_them(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first.rs");
    let second = directory.path().join("second.rs");
    fs::write(&first, "first").unwrap();
    fs::write(&second, "second").unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .build();
    for path in [&first, &second] {
        platform.shell_mut().open_document(
            retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
            path.to_str().unwrap(),
        );
        platform.flush_requests().unwrap();
    }
    let first_tab = format!("doc.tab.projects.source:{}", first.display());
    let second_tab = format!("doc.tab.projects.source:{}", second.display());
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.source", "second").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-a").unwrap();
    ui.type_text("second edited").unwrap();
    ui.click(&first_tab).unwrap();
    ui.expect_text("doc.source", "first").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-a").unwrap();
    ui.type_text("first edited").unwrap();
    ui.press("ctrl-alt-s").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
    ui.expect_selected(&first_tab, true).unwrap();
    ui.click(&second_tab).unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
    assert_eq!(fs::read_to_string(&first).unwrap(), "first edited");
    assert_eq!(fs::read_to_string(&second).unwrap(), "second edited");
    ui.click("doc.source").unwrap();
    ui.press("ctrl-z").unwrap();
    ui.expect_text("doc.save-state", "Modified").unwrap();
    ui.click("menu.file").unwrap();
    ui.click("menu.file.save-all").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
    assert_ne!(fs::read_to_string(&second).unwrap(), "second edited");
}

#[gpui::test]
fn save_as_asks_before_replacing_and_only_its_button_agrees(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let (original, target) = (root.join("source.rs"), root.join("target.rs"));
    fs::write(&original, "original").unwrap();
    fs::write(&target, "theirs").unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .build();
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        original.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let mut driver = Headless::launch(cx, platform);
    scenarios::replace_source_text(&mut Ui::new(&mut driver), "mine").unwrap();
    let ask = |driver: &mut Headless| {
        Ui::new(driver).press("ctrl-shift-s").unwrap();
        driver.frame();
        assert!(driver.cx.did_prompt_for_new_path());
        driver
            .cx
            .simulate_new_path_selection(|_| Some(target.clone()));
        Ui::new(driver)
            .expect_text_contains("dialog.overwrite.message", "Replace target.rs?")
            .unwrap();
    };
    let unchanged = || {
        assert_eq!(fs::read_to_string(&original).unwrap(), "original");
        assert_eq!(fs::read_to_string(&target).unwrap(), "theirs");
    };

    for refusal in ["escape", "enter", "dialog.overwrite.cancel"] {
        ask(&mut driver);
        let mut ui = Ui::new(&mut driver);
        let mark = ui.trace_mark().unwrap();
        match refusal {
            "escape" | "enter" => ui.press(refusal).unwrap(),
            button => ui.click(button).unwrap(),
        }
        ui.expect_absent("dialog.overwrite.confirm").unwrap();
        ui.expect_trace(mark, &[("dialog.closed", "overwrite.cancel")])
            .unwrap();
        ui.expect_text("status.message", "Replace cancelled")
            .unwrap();
        ui.expect_text("doc.save-state", "Modified").unwrap();
        unchanged();
    }

    // A lost click leaves the question open and the files alone.
    ask(&mut driver);
    let mut broken = Sabotage::new(&mut driver, Fault::DropPointer, Duration::from_millis(20));
    let mut ui = Ui::new(&mut broken);
    ui.click("dialog.overwrite.confirm").unwrap();
    expect_failure(
        ui.expect_absent("dialog.overwrite.confirm"),
        "dialog.overwrite.confirm",
    );
    unchanged();

    let mut ui = Ui::new(&mut driver);
    ui.click("dialog.overwrite.confirm").unwrap();
    ui.expect_absent("dialog.overwrite.confirm").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
    ui.expect_present(&format!("doc.tab.projects.source:{}", target.display()))
        .unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "mine");
    assert_eq!(fs::read_to_string(&original).unwrap(), "original");
}

#[cfg(unix)]
#[gpui::test]
fn save_as_confirms_a_write_only_target(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let (original, target) = (root.join("source.rs"), root.join("write-only.rs"));
    fs::write(&original, "original").unwrap();
    fs::write(&target, "theirs").unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o200)).unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .build();
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        original.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    scenarios::replace_source_text(&mut ui, "mine").unwrap();
    ui.press("ctrl-shift-s").unwrap();
    driver.frame();
    assert!(driver.cx.did_prompt_for_new_path());
    driver
        .cx
        .simulate_new_path_selection(|_| Some(target.clone()));

    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("dialog.overwrite.message", "Replace write-only.rs?")
        .unwrap();
    ui.click("dialog.overwrite.confirm").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o200
    );
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(fs::read_to_string(target).unwrap(), "mine");
    assert_eq!(fs::read_to_string(original).unwrap(), "original");
}

#[gpui::test]
fn save_as_refuses_a_writable_file_open_in_the_log_viewer(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let packages = sample_packages();
    let root = packages.path().canonicalize().unwrap();
    let original = root.join("source.rs");
    let target = root.join("sample-workspace/data/auth.log");
    fs::write(&original, "original").unwrap();
    let log = fs::read(&target).unwrap();
    assert!(!target.metadata().unwrap().permissions().readonly());
    let alias = root.join("auth-alias.log");
    fs::hard_link(&target, &alias).unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(LogsModule)
        .module(Package::load(&root.join("sample-workspace")).unwrap())
        .build();
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        original.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.click(SOURCE_AUTH).unwrap();
    ui.expect_selected(TAB_AUTH, true).unwrap();
    ui.click(&format!("doc.tab.projects.source:{}", original.display()))
        .unwrap();
    scenarios::replace_source_text(&mut ui, "mine").unwrap();
    let choose = |driver: &mut Headless, path: &std::path::Path| {
        Ui::new(driver).press("ctrl-shift-s").unwrap();
        driver.frame();
        assert!(driver.cx.did_prompt_for_new_path());
        driver
            .cx
            .simulate_new_path_selection(|_| Some(path.to_owned()));
    };
    for path in [&target, &alias] {
        choose(&mut driver, path);
        let mut ui = Ui::new(&mut driver);
        ui.expect_tooltip(
            "status.message",
            &format!("{}: it is open in another document", path.display()),
        )
        .unwrap();
        ui.expect_absent("dialog.overwrite.confirm").unwrap();
    }

    let rotated = root.join("auth-rotated.log");
    let replacement = root.join("incoming.log");
    let current_alias = root.join("current-alias.log");
    let new_log = b"2026-11-28T00:00:00Z INFO auth: new log\n";
    fs::write(&replacement, new_log).unwrap();
    fs::hard_link(&replacement, &current_alias).unwrap();
    choose(&mut driver, &current_alias);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("dialog.overwrite.message", "Replace current-alias.log?")
        .unwrap();

    // Rotate the log without reloading its viewer, while the question is open.
    fs::rename(&target, &rotated).unwrap();
    fs::rename(&replacement, &target).unwrap();
    ui.click("dialog.overwrite.confirm").unwrap();
    let refusal = format!(
        "{}: it is open in another document",
        current_alias.display()
    );
    ui.expect_tooltip("status.message", &refusal).unwrap();

    let second_alias = root.join("second-current-alias.log");
    fs::hard_link(&target, &second_alias).unwrap();
    let mark = ui.trace_mark().unwrap();
    choose(&mut driver, &second_alias);
    let mut ui = Ui::new(&mut driver);
    ui.expect_tooltip(
        "status.message",
        &format!("{}: it is open in another document", second_alias.display()),
    )
    .unwrap();
    ui.expect_absent("dialog.overwrite.confirm").unwrap();
    ui.expect_trace_count(mark, "dialog.opened", "overwrite", 0)
        .unwrap();
    ui.expect_text_contains("doc.save-state", "it is open in another document")
        .unwrap();
    ui.expect_text("doc.source", "mine").unwrap();
    ui.expect_present(TAB_AUTH).unwrap();
    assert_eq!(fs::read_to_string(&original).unwrap(), "original");
    assert_eq!(fs::read(&target).unwrap(), new_log);
    assert_eq!(fs::read(&current_alias).unwrap(), new_log);
    assert_eq!(fs::read(&second_alias).unwrap(), new_log);
    assert_eq!(fs::read(&rotated).unwrap(), log);
    assert_eq!(fs::read(&alias).unwrap(), log);
}

#[gpui::test]
fn reload_uses_discard_controls_and_resets_the_editor_only_after_success(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.rs");
    fs::write(&path, "original").unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .build();
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        path.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let tab = format!("doc.tab.projects.source:{}", path.display());
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.source", "original").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-a").unwrap();
    ui.type_text("mine").unwrap();
    fs::write(&path, "external").unwrap();
    ui.click("menu.file").unwrap();
    ui.click("menu.file.reload").unwrap();
    ui.click("dialog.discard.cancel").unwrap();
    ui.expect_text("doc.source", "mine").unwrap();
    ui.click("menu.file").unwrap();
    ui.click("menu.file.reload").unwrap();
    ui.click("dialog.discard.confirm").unwrap();
    ui.expect_text("doc.source", "external").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
    ui.expect_text_contains("status.message", "Reloaded")
        .unwrap();
    ui.expect_selected(&tab, true).unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-z").unwrap();
    ui.expect_text("doc.source", "external").unwrap();
    fs::remove_file(&path).unwrap();
    ui.click("menu.file").unwrap();
    ui.click("menu.file.reload").unwrap();
    ui.expect_text_contains("doc.save-state", "Cannot reload")
        .unwrap();
    ui.expect_text("doc.source", "external").unwrap();
    fs::write(&path, "recovered").unwrap();
    ui.click("menu.file").unwrap();
    ui.click("menu.file.reload").unwrap();
    ui.expect_text("doc.source", "recovered").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
}

/// An editor platform without Projects that keeps unsaved text in recovery files in `state`.
fn recovering_platform(state: &Path) -> Platform {
    Platform::builder()
        .module(retrowork_editor::EditorModule)
        .recovery_directory(state)
        .build()
}

/// Leaves unsaved `text` for `path` in `state`, as a session that was
/// terminated would, without running any shutdown code.
fn interrupted_session(path: &Path, state: &Path, text: &str) {
    use retrowork_platform::document_session::SourceEvent;
    let mut platform = recovering_platform(state);
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        path.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let id = platform.shell().active_document().unwrap().id;
    let session = loop {
        if let Some(ViewContent::Source(model)) = platform.document_content(id)
            && let Some(session) = model.editing
        {
            break session;
        }
        platform.wait(Duration::from_millis(50));
        platform.pump();
    };
    let mut edited = session.text();
    edited.remove(0..edited.len());
    edited.insert(0, text);
    platform
        .view_event(
            &retrowork_platform::ViewTarget::Document(id),
            SourceEvent::Edited(edited).into(),
        )
        .unwrap();
    platform
        .persistence()
        .unwrap()
        .flush(Duration::from_secs(5))
        .unwrap();
    // Its recovery file is now what a killed process leaves; dropping it
    // releases the file's lock for the next session in this test process.
    drop(platform);
}

/// A source file with unsaved text from an interrupted session.
struct Interrupted {
    _directory: tempfile::TempDir,
    path: std::path::PathBuf,
    state: std::path::PathBuf,
}

impl Interrupted {
    fn new(text: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap().join("source.rs");
        fs::write(&path, "original").unwrap();
        let state = directory.path().join("state");
        interrupted_session(&path, &state, text);
        Self {
            _directory: directory,
            path,
            state,
        }
    }

    fn resource(&self) -> &str {
        self.path.to_str().unwrap()
    }

    /// The texts the recovery files hold now.
    fn stored(&self, driver: &Headless) -> Vec<String> {
        let workbench = driver.workbench.clone();
        let persistence = driver
            .cx
            .read(|cx| workbench.read(cx).platform().persistence().unwrap());
        persistence.flush(Duration::from_secs(5)).unwrap();
        retrowork_testkit::e2e::recovered_texts(&self.state).unwrap()
    }
}

#[gpui::test]
fn restore_button_reopens_the_file_with_its_unsaved_text(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let interrupted = Interrupted::new("recovered text");
    let mut driver = Headless::launch(cx, recovering_platform(&interrupted.state));
    let mut ui = Ui::new(&mut driver);
    ui.expect_present(scenarios::RECOVERY_DISCARD).unwrap();
    // The modal owns input: shortcuts behind it do nothing.
    let mark = ui.trace_mark().unwrap();
    ui.press("ctrl-q").unwrap();
    ui.expect_no_trace(mark, "command.executed").unwrap();
    scenarios::restore_recovered_source(
        &mut ui,
        interrupted.resource(),
        scenarios::RECOVERY_RESTORE,
        "recovered text",
        "Modified",
    )
    .unwrap();
    ui.expect_count("dialog.recovery.", 0).unwrap();
    assert_eq!(fs::read_to_string(&interrupted.path).unwrap(), "original");
    assert_eq!(interrupted.stored(&driver), ["recovered text"]);
    let mut ui = Ui::new(&mut driver);
    ui.click("doc.source").unwrap();
    ui.press("ctrl-s").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
    assert_eq!(
        fs::read_to_string(&interrupted.path).unwrap(),
        "recovered text"
    );
    assert!(interrupted.stored(&driver).is_empty());
}

/// A source file with unsaved text whose path then became a symlink to another file.
fn interrupted_then_redirected(text: &str) -> (Interrupted, std::path::PathBuf) {
    let interrupted = Interrupted::new(text);
    let other = interrupted.path.with_file_name("other.rs");
    fs::write(&other, "original").unwrap();
    fs::remove_file(&interrupted.path).unwrap();
    std::os::unix::fs::symlink(&other, &interrupted.path).unwrap();
    (interrupted, other)
}

#[gpui::test]
fn a_refused_draft_is_saved_to_a_new_file_through_the_dialog(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let (interrupted, other) = interrupted_then_redirected("recovered text");
    let occupied = interrupted.path.with_file_name("occupied.rs");
    fs::write(&occupied, "mine").unwrap();
    let copy = interrupted.path.with_file_name("copy.rs");
    let mut driver = Headless::launch(cx, recovering_platform(&interrupted.state));
    let mut ui = Ui::new(&mut driver);
    ui.click(scenarios::RECOVERY_RESTORE).unwrap();
    ui.expect_present(scenarios::DRAFT_SAVE).unwrap();
    ui.expect_text_contains("dialog.recovery.draft.0", "source.rs")
        .unwrap();

    // Cancelling the picker keeps the draft listed.
    ui.click(scenarios::DRAFT_SAVE).unwrap();
    assert!(driver.cx.did_prompt_for_new_path());
    driver.cx.simulate_new_path_selection(|directory| {
        assert_eq!(directory, interrupted.path.parent().unwrap());
        None
    });
    driver.frame();
    let mut ui = Ui::new(&mut driver);
    ui.expect_present(scenarios::DRAFT_SAVE).unwrap();

    // An occupied destination fails and the draft returns for another try.
    ui.click(scenarios::DRAFT_SAVE).unwrap();
    driver
        .cx
        .simulate_new_path_selection(|_| Some(occupied.clone()));
    let mut ui = Ui::new(&mut driver);
    ui.expect_output_contains("Could not save the recovered changes")
        .unwrap();
    ui.expect_present(scenarios::DRAFT_SAVE).unwrap();
    assert_eq!(fs::read_to_string(&occupied).unwrap(), "mine");

    // A fresh path receives exactly the draft and retires it.
    ui.click(scenarios::DRAFT_SAVE).unwrap();
    driver
        .cx
        .simulate_new_path_selection(|_| Some(copy.clone()));
    let mut ui = Ui::new(&mut driver);
    ui.expect_output_contains("Saved the recovered changes")
        .unwrap();
    ui.expect_absent(scenarios::DRAFT_SAVE).unwrap();
    assert_eq!(fs::read_to_string(&copy).unwrap(), "recovered text");
    assert_eq!(fs::read_to_string(&other).unwrap(), "original");
    ui.press("escape").unwrap();
    ui.expect_absent(scenarios::DRAFT_CLOSE).unwrap();
    assert!(interrupted.stored(&driver).is_empty());
}

#[gpui::test]
fn the_refused_draft_dialog_keeps_the_draft_when_it_is_closed(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let (interrupted, other) = interrupted_then_redirected("recovered text");
    let mut driver = Headless::launch(cx, recovering_platform(&interrupted.state));
    let mut ui = Ui::new(&mut driver);
    ui.click(scenarios::RECOVERY_RESTORE).unwrap();
    ui.click(scenarios::DRAFT_CLOSE).unwrap();
    ui.expect_absent(scenarios::DRAFT_SAVE).unwrap();
    assert_eq!(interrupted.stored(&driver), ["recovered text"]);
    assert_eq!(fs::read_to_string(&other).unwrap(), "original");
}

#[gpui::test]
fn broken_input_fails_the_refused_draft_steps(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let patience = Duration::from_millis(20);
    for (fault, control) in [
        (Fault::DropPointer, scenarios::DRAFT_SAVE),
        // 40 px lower misses the button row.
        (
            Fault::MisaimPointer { dx: 0., dy: 40. },
            scenarios::DRAFT_SAVE,
        ),
    ] {
        let (interrupted, _) = interrupted_then_redirected("recovered text");
        let mut driver = Headless::launch(cx, recovering_platform(&interrupted.state));
        Ui::new(&mut driver)
            .click(scenarios::RECOVERY_RESTORE)
            .unwrap();
        let mut broken = Sabotage::new(&mut driver, fault, patience);
        let mut ui = Ui::new(&mut broken);
        ui.click(control).unwrap();
        expect_failure(
            ui.expect_output_contains("Saved the recovered changes"),
            "Saved the recovered changes",
        );
        assert!(!driver.cx.did_prompt_for_new_path());
    }
}

#[gpui::test]
fn escape_restores_and_discard_deletes_only_the_recovered_text(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let interrupted = Interrupted::new("kept by escape");
    let mut driver = Headless::launch(cx, recovering_platform(&interrupted.state));
    scenarios::restore_recovered_source(
        &mut Ui::new(&mut driver),
        interrupted.resource(),
        "escape",
        "kept by escape",
        "Modified",
    )
    .unwrap();

    let discarded = Interrupted::new("unwanted");
    let mut driver = Headless::launch(cx, recovering_platform(&discarded.state));
    scenarios::discard_recovered_source(&mut Ui::new(&mut driver), discarded.resource()).unwrap();
    Ui::new(&mut driver).expect_absent("doc.source").unwrap();
    assert!(discarded.stored(&driver).is_empty());
    assert_eq!(fs::read_to_string(&discarded.path).unwrap(), "original");
}

#[gpui::test]
fn broken_input_fails_the_recovery_steps(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let patience = Duration::from_millis(20);
    for (fault, control) in [
        (Fault::DropPointer, scenarios::RECOVERY_RESTORE),
        // 40 px lower misses the button row.
        (
            Fault::MisaimPointer { dx: 0., dy: 40. },
            scenarios::RECOVERY_RESTORE,
        ),
        (Fault::DropKeyboard, "escape"),
    ] {
        let interrupted = Interrupted::new("recovered text");
        let mut driver = Headless::launch(cx, recovering_platform(&interrupted.state));
        Ui::new(&mut driver)
            .expect_present(scenarios::RECOVERY_RESTORE)
            .unwrap();
        let mut broken = Sabotage::new(&mut driver, fault, patience);
        expect_failure(
            scenarios::restore_recovered_source(
                &mut Ui::new(&mut broken),
                interrupted.resource(),
                control,
                "recovered text",
                "Modified",
            ),
            "`dialog.recovery.restore` to be absent",
        );
        assert_eq!(fs::read_to_string(&interrupted.path).unwrap(), "original");
    }
    let interrupted = Interrupted::new("recovered text");
    let mut driver = Headless::launch(cx, recovering_platform(&interrupted.state));
    Ui::new(&mut driver)
        .expect_present(scenarios::RECOVERY_RESTORE)
        .unwrap();
    let mut broken = Sabotage::new(&mut driver, Fault::DropPointer, patience);
    expect_failure(
        scenarios::discard_recovered_source(&mut Ui::new(&mut broken), interrupted.resource()),
        "`dialog.recovery.restore` to be absent",
    );
    assert_eq!(interrupted.stored(&driver), ["recovered text"]);
}

/// Registers a language server whose program does not exist, for `.fake`
/// files analysed with their own folder.
struct MissingServer;

impl Module for MissingServer {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(
            "test.missing-server",
            "Missing",
            semver::Version::new(1, 0, 0),
        )
        .depends_on(Dependency::literal(
            retrowork_language_server::MODULE_ID,
            "^0.1",
        ))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let servers: Rc<retrowork_language_server::LanguageServers> = cx.require_service()?;
        servers.register(
            cx,
            retrowork_language_server::ServerSpec {
                process: None,
                workspace_command: None,
                name: "missing-server".into(),
                language_id: "fake".into(),
                extensions: vec!["fake".into()],
                program: "/nonexistent/retrowork-language-server".into(),
                args: Vec::new(),
                initialization_options: std::rc::Rc::new(|_, _| serde_json::Value::Null),
                root: |file| file.parent().map(Path::to_path_buf),
                workspace_root: None,
                start_timeout: Duration::from_secs(5),
                install_hint: "Install it first.".into(),
            },
        )
    }
}

/// A window with `source.fake` open, whose language server cannot start.
fn missing_server_window(cx: &mut TestAppContext, folder: &Path) -> Headless {
    let path = folder.join("source.fake");
    fs::write(&path, "text").unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(retrowork_language_server::LanguageServerModule)
        .module(MissingServer)
        .build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        path.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    Headless::launch(cx, platform)
}

/// Shows the failed server in the Language Servers view, then restarts it
/// through the Tools menu with the pointer.
fn restart_failed_server(ui: &mut Ui<'_>, folder: &Path) -> Outcome {
    const TAB: &str = "dock.bottom.tab.language-server.servers";
    const ROW: &str = "view.language-server.servers.row.0";
    const RESTART: &str = "menu.tools.restart-language-servers";
    let failed = "Failed: cannot be started: cannot start `/nonexistent/retrowork-language-server`: \
                  No such file or directory (os error 2). Install it first.";
    let row = |restarts: &str| {
        [
            "missing-server",
            &folder.display().to_string(),
            failed,
            "0",
            restarts,
        ]
        .join("\t")
    };
    ui.click(TAB)?;
    ui.expect_selected(TAB, true)?;
    // The file is read on a worker thread before its server is started.
    ui.allowing(Duration::from_secs(10), |ui| ui.expect_text(ROW, &row("0")))?;
    ui.checkpoint("server-failed")?;
    let mark = ui.trace_mark()?;
    ui.click("menu.tools")?;
    ui.click(RESTART)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("ui.mouse_down", ""),
            (
                "command.executed",
                retrowork_language_server::COMMAND_RESTART,
            ),
        ],
    )?;
    ui.expect_text(ROW, &row("1"))?;
    ui.click("dock.bottom.tab.output")?;
    ui.expect_output_contains("Use Tools > Restart Language Servers to start it again.")?;
    ui.checkpoint("server-restarted")
}

#[gpui::test]
fn a_language_server_that_cannot_start_is_listed_and_restarted_from_the_tools_menu(
    cx: &mut TestAppContext,
) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let folder = fs::canonicalize(folder.path()).unwrap();
    let mut driver = missing_server_window(cx, &folder);
    restart_failed_server(&mut Ui::new(&mut driver), &folder).unwrap();

    let mut driver = missing_server_window(cx, &folder);
    let mut broken = Sabotage::new(&mut driver, Fault::DropPointer, Duration::from_millis(20));
    expect_failure(
        restart_failed_server(&mut Ui::new(&mut broken), &folder),
        "`dock.bottom.tab.language-server.servers` selected = true",
    );
}

#[gpui::test]
fn the_restart_menu_item_is_disabled_until_a_language_server_has_started(cx: &mut TestAppContext) {
    let platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(retrowork_language_server::LanguageServerModule)
        .module(MissingServer)
        .build();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.click("menu.tools").unwrap();
    let item = ui.visible("menu.tools.restart-language-servers").unwrap();
    assert_eq!(
        item.disabled_reason.as_deref(),
        Some("No language server has started; open a file that one handles")
    );
    let mark = ui.trace_mark().unwrap();
    ui.click("menu.tools.restart-language-servers").unwrap();
    ui.expect_no_trace(mark, "command.executed").unwrap();
    ui.checkpoint("restart-disabled").unwrap();
}

/// The workspace fixture copied into `folder`, with `app/src/main.rs` open
/// in a window with the editor, Projects, Cargo and rust-analyzer. Returns the
/// window and the resource of the open document.
fn rust_window(cx: &mut TestAppContext, folder: &Path) -> (Headless, String) {
    let (platform, main) = rust_platform(folder);
    (Headless::launch(cx, platform), main)
}

fn rust_platform(folder: &Path) -> (Platform, String) {
    let workspace = copy_rust_workspace(folder);
    open_rust_main(&workspace, rust_modules())
}

fn copy_rust_workspace(folder: &Path) -> PathBuf {
    let fixture = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/projects/workspace"
    ));
    let workspace = folder.join("workspace");
    copy_dir(fixture, &workspace);
    workspace
}

fn open_rust_main(workspace: &Path, builder: PlatformBuilder) -> (Platform, String) {
    let main = workspace.join("app/src/main.rs").display().to_string();
    let mut platform = builder.build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        &main,
    );
    platform.flush_requests().unwrap();
    (platform, main)
}

fn rust_modules() -> PlatformBuilder {
    Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(retrowork_cargo::CargoModule)
        .module(retrowork_language_server::LanguageServerModule)
        // These tests read no crate modules, so they have no program for it.
        .module(retrowork_rust::RustModule::new("/missing/retrowork"))
}

#[gpui::test]
fn a_missing_module_worker_is_explained_in_a_narrow_tree_and_retried_by_one_click(
    cx: &mut TestAppContext,
) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects/module-recovery");
    copy_dir(&fixture, &directory.path().join("fixtures/module-recovery"));
    let store = retrowork_platform::StateStore::new(directory.path().join("state.json"));
    let mut layout = retrowork_platform::DockLayout::default();
    layout.left.size = 180.;
    // Leaves room to see a long reason at once.
    layout.left_lower.visible = false;
    store
        .save(&serde_json::json!({
            "schema": retrowork_platform::state::STATE_SCHEMA_VERSION,
            "layout": layout,
        }))
        .unwrap();
    let platform = rust_modules()
        .module(retrowork_workbench::views::WorkbenchModule)
        .state_store(store)
        .build();
    let mut driver = Headless::launch(cx, platform);
    driver.files = Some(directory.path().to_owned());
    let mut ui = Ui::new(&mut driver);
    scenarios::explain_missing_worker(&mut ui).unwrap();
    scenarios::use_project_without_modules(&mut ui).unwrap();

    let mut broken = Sabotage::new(&mut driver, Fault::DropPointer, Duration::from_millis(100));
    expect_failure(
        scenarios::retry_modules(&mut Ui::new(&mut broken)),
        "trace has no `project.source-tree-opened",
    );
    let mut ui = Ui::new(&mut driver);
    scenarios::expect_modules_unread(&mut ui).unwrap();
    scenarios::retry_modules(&mut ui).unwrap();
    scenarios::expect_modules_unread_after_retry(&mut ui).unwrap();
    scenarios::explain_nested_failure(&mut ui).unwrap();
}

#[gpui::test]
fn projects_disclosure_and_files_use_the_rows_under_the_pointer(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("module-tree");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects/module-tree");
    retrowork_testkit::e2e::copy_dir(&fixture, &workspace).unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(retrowork_cargo::CargoModule)
        .build();
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_OPEN),
            Some(&serde_json::json!({ "directory": workspace })),
        )
        .unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    let library = scenarios::project_node("target:module-tree:lib:module_tree");
    ui.expect_selected(scenarios::PROJECTS_TAB, true).unwrap();
    ui.expect_text(&library, "collapsed").unwrap();
    scenarios::expand_module_tree(&mut ui).unwrap();
    ui.expect_present(&scenarios::project_node(
        "source-trees/target:module-tree:lib:module_tree/status",
    ))
    .unwrap();
    ui.click(&format!("{library}.disclosure")).unwrap();
    ui.expect_text(&library, "collapsed").unwrap();

    ui.click(scenarios::FILES_TAB).unwrap();
    ui.click(&scenarios::file_node(".")).unwrap();
    ui.double_click(&scenarios::file_node("workspace-notes.txt"))
        .unwrap();
    ui.expect_text_contains("doc.source", "Notes for the module workspace.")
        .unwrap();
    scenarios::prepare_module_tree(&mut ui).unwrap();

    let mut broken = Sabotage::new(
        &mut driver,
        Fault::MisaimPointer { dx: 0., dy: 24. },
        Duration::from_millis(100),
    );
    expect_failure(
        scenarios::expand_module_tree(&mut Ui::new(&mut broken)),
        "trace has no `project.source-tree-toggled p1/target:module-tree:lib:module_tree`",
    );
}

fn source_test_window(cx: &mut TestAppContext, directory: &Path) -> Headless {
    cx.background_executor.allow_parking();
    let fixtures = directory.join("fixtures");
    fs::create_dir(&fixtures).unwrap();
    let workspace = fixtures.join("source-tests");
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects/source-tests");
    copy_dir(&fixture, &workspace);
    let mut platform = rust_modules().build();
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_OPEN),
            Some(&serde_json::json!({ "directory": workspace })),
        )
        .unwrap();
    let mut driver = Headless::launch(cx, platform);
    driver.files = Some(directory.to_owned());
    driver
}

#[gpui::test]
fn source_test_gutter_runs_the_pointed_case_and_reruns_the_saved_fix(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let mut driver = source_test_window(cx, directory.path());
    let mut ui = Ui::new(&mut driver);
    scenarios::exercise_source_tests(&mut ui).unwrap();
    scenarios::exercise_source_test_debug(&mut ui).unwrap();
    scenarios::exercise_source_test_error(&mut ui).unwrap();
    scenarios::exercise_parallel_test_output(&mut ui).unwrap();
}

#[gpui::test]
fn source_test_gutter_rejects_a_click_on_the_sibling(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let mut driver = source_test_window(cx, directory.path());
    scenarios::detect_wrong_source_test(&mut driver).unwrap();
}

/// A window with both Problem Details projects open and the first one active.
/// Copies two fixture projects into `directory` and saves a session that
/// opens both, the first one active, with `layout` when given.
fn seed_two_projects(directory: &Path, projects: [&str; 2], layout: Option<DockLayout>) {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects");
    let roots = projects.map(|project| directory.join(project));
    for root in &roots {
        copy_dir(&fixtures.join(root.file_name().unwrap()), root);
    }
    let mut saved = serde_json::json!({
        "schema": retrowork_platform::state::STATE_SCHEMA_VERSION,
        "active_views": { "left": "projects.tree" },
        "modules": { "retrowork.projects": {
            "open": [{ "root": roots[0] }, { "root": roots[1] }],
            "active": roots[0],
        }},
    });
    if let Some(layout) = layout {
        saved["layout"] = serde_json::to_value(layout).unwrap();
    }
    StateStore::new(directory.join("state/state.json"))
        .save(&saved)
        .unwrap();
}

/// A window with the Rust modules and the workbench's own that keeps its
/// session in `directory`.
fn saved_rust_window(cx: &mut TestAppContext, directory: &Path) -> Headless {
    cx.background_executor.allow_parking();
    let platform = rust_modules()
        .module(retrowork_workbench::views::WorkbenchModule)
        .state_store(StateStore::new(directory.join("state/state.json")))
        .build();
    Headless::launch(cx, platform)
}

fn problem_details_window(cx: &mut TestAppContext, directory: &Path) -> Headless {
    let mut layout = DockLayout::default();
    // Room for every problem of the scenario at once.
    layout.bottom.size = 320.;
    seed_two_projects(directory, scenarios::DETAILS_PROJECTS, Some(layout));
    saved_rust_window(cx, directory)
}

#[gpui::test]
fn problem_details_open_from_problems_and_ignore_a_dropped_enter(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let directory = fs::canonicalize(directory.path()).unwrap();
    let mut driver = problem_details_window(cx, &directory);
    run(scenarios::PROBLEM_DETAILS, &mut driver).unwrap();

    let mut ui = Ui::new(&mut driver);
    ui.click(scenarios::PROBLEMS_TAB).unwrap();
    scenarios::select_problem_by_keyboard(&mut ui).unwrap();
    let mut broken = Sabotage::new(&mut driver, Fault::DropKeyboard, Duration::from_millis(20));
    expect_failure(
        scenarios::open_problem_by_enter(&mut Ui::new(&mut broken)),
        "trace has no `ui.key_down enter`",
    );
    scenarios::expect_problem_details_closed(&mut Ui::new(&mut driver)).unwrap();
}

#[gpui::test]
fn toolbar_runs_the_selected_target_and_keeps_its_style_after_a_restart(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let directory = fs::canonicalize(directory.path()).unwrap();
    seed_two_projects(&directory, scenarios::TOOLBAR_PROJECTS, None);
    let mut wide = saved_rust_window(cx, &directory);
    run(scenarios::TOOLBAR_TARGETS, &mut wide).unwrap();
    let persistence = wide.cx.read(|cx| {
        let platform = wide.workbench.read(cx).platform();
        platform.begin_shutdown().unwrap()
    });
    persistence.shutdown(Duration::from_secs(10)).unwrap();
    wide.cx
        .update_window(wide.window, |_, window, _| window.remove_window())
        .unwrap();

    let mut narrow = saved_rust_window(cx, &directory);
    narrow.events().simulate_resize(size(px(760.), px(780.)));
    scenarios::toolbar_at_narrow_width(&mut Ui::new(&mut narrow)).unwrap();
}

#[gpui::test]
fn a_click_beside_run_opens_the_run_selector_and_starts_nothing(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let directory = fs::canonicalize(directory.path()).unwrap();
    seed_two_projects(&directory, scenarios::TOOLBAR_PROJECTS, None);
    let mut driver = saved_rust_window(cx, &directory);
    scenarios::prepare_toolbar_run(&mut Ui::new(&mut driver)).unwrap();
    let fault = Fault::MisaimPointer { dx: -28., dy: 0. };
    let mut broken = Sabotage::new(&mut driver, fault, Duration::from_millis(20));
    expect_failure(
        scenarios::run_from_toolbar(&mut Ui::new(&mut broken)),
        "trace has no `ui.activate toolbar.projects.run`",
    );
    let mut ui = Ui::new(&mut driver);
    ui.expect_present("toolbar.projects.run-configuration.selected-target")
        .unwrap();
    ui.expect_no_trace(0, "task.started").unwrap();
}

#[gpui::test]
fn rust_analyzer_diagnostics_and_navigation_work_through_the_controls(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let folder = fs::canonicalize(folder.path()).unwrap();
    let (mut driver, main) = rust_window(cx, &folder.join("working"));
    scenarios::diagnose_and_navigate_rust(&mut Ui::new(&mut driver), &main).unwrap();

    let (mut driver, main) = rust_window(cx, &folder.join("broken"));
    let mut broken = Sabotage::new(&mut driver, Fault::DropKeyboard, Duration::from_millis(20));
    expect_failure(
        scenarios::diagnose_and_navigate_rust(&mut Ui::new(&mut broken), &main),
        "`doc.position` to contain \"Ln 2, Col 1\"",
    );
}

#[gpui::test]
fn definition_navigation_uses_the_pointer_and_caret(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let files = folder.path().canonicalize().unwrap();
    let workspace = copy_rust_workspace(&files);
    scenarios::seed_definitions(&workspace).unwrap();
    let config = files.join("config");
    fs::create_dir(&config).unwrap();
    let (platform, _) = open_rust_main(
        &workspace,
        rust_modules()
            .module(retrowork_workbench::views::WorkbenchModule)
            .user_settings(config.join("settings.toml")),
    );
    let mut driver = Headless::launch(cx, platform);
    driver.files = Some(files);
    let mut ui = Ui::new(&mut driver);
    scenarios::wait_for_rust_symbol_navigation(&mut ui).unwrap();
    scenarios::exercise_definitions(&mut ui).unwrap();
    let pointer = scenarios::prepare_definition_pointer(&mut ui).unwrap();
    let mut broken = Sabotage::new(&mut driver, Fault::DropControl, Duration::from_millis(20));
    expect_failure(
        scenarios::follow_method_definition(&mut Ui::new(&mut broken), pointer),
        "trace has no `ui.activate doc.definition-click`",
    );
    Ui::new(&mut driver)
        .expect_text_contains("doc.position", "Ln 5, Col 38")
        .unwrap();
}

#[gpui::test]
fn rust_analyzer_workspace_and_cursor_navigation_work_through_the_controls(
    cx: &mut TestAppContext,
) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let folder = fs::canonicalize(folder.path()).unwrap();
    let (mut driver, _) = rust_window(cx, &folder);
    let mut ui = Ui::new(&mut driver);
    scenarios::wait_for_rust_symbol_navigation(&mut ui).unwrap();
    scenarios::navigate_rust_symbols(&mut ui).unwrap();
}

#[gpui::test]
fn rust_analyzer_assistance_works_through_the_controls(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let folder = fs::canonicalize(folder.path()).unwrap();
    let (mut driver, _) = rust_window(cx, &folder.join("working"));
    scenarios::assist_rust(&mut Ui::new(&mut driver)).unwrap();

    let (mut driver, _) = rust_window(cx, &folder.join("broken"));
    let mut broken = Sabotage::new(&mut driver, Fault::DropKeyboard, Duration::from_millis(20));
    // Dropped keys prevent reaching the first caret checkpoint after eight Right presses.
    expect_failure(
        scenarios::assist_rust(&mut Ui::new(&mut broken)),
        "`doc.position` to contain \"Ln 2, Col 9 ·\"",
    );
}

#[gpui::test]
fn complete_from_the_editor_context_menu_uses_the_caret_list(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let (mut driver, _) = rust_window(cx, &root);
    let mut ui = Ui::new(&mut driver);
    scenarios::prepare_rust_assistance(&mut ui).unwrap();
    scenarios::complete_by_context_menu(&mut ui).unwrap();
}

#[gpui::test]
fn completion_import_uses_the_source_list_and_detects_a_dropped_click(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let fixture = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/projects/workspace"
    ));
    copy_dir(fixture, &root.join("fixtures/workspace"));
    let mut driver = Headless::launch(cx, rust_modules().build());
    driver.files = Some(root);
    let mut ui = Ui::new(&mut driver);
    scenarios::open_project(&mut ui, "workspace", "workspace").unwrap();
    scenarios::rust_completion_import(&mut ui).unwrap();
    scenarios::prepare_rust_completion_import(&mut ui).unwrap();
    let mut broken = Sabotage::new(&mut driver, Fault::DropPointer, Duration::from_millis(200));
    expect_failure(
        scenarios::accept_rust_completion_import(&mut Ui::new(&mut broken)),
        "`status.message`",
    );
}

#[gpui::test]
fn missing_trait_members_and_match_arms_use_the_source_controls(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    copy_rust_workspace(&root.join("fixtures"));
    let mut driver = Headless::launch(cx, rust_modules().build());
    driver.files = Some(root);
    scenarios::open_project(&mut Ui::new(&mut driver), "workspace", "workspace").unwrap();
    run(scenarios::RUST_MISSING_ITEMS, &mut driver).unwrap();
}

#[gpui::test]
fn the_tenth_source_choice_can_be_reached_with_the_mouse(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("choices.rs");
    fs::write(&file, "fn main() {}\n").unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(retrowork_language_server::LanguageServerModule)
        .build();
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        file.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let document = platform.shell().active_document().unwrap().id;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let session = loop {
        platform.pump();
        if let Some(session) = platform
            .shell()
            .document(document)
            .unwrap()
            .provider
            .analysis_session()
        {
            break session;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the source did not open"
        );
        platform.wait(Duration::from_millis(20));
    };
    let choices = retrowork_platform::SourceChoices {
        title: "Code Actions",
        owner: ViewId::literal(retrowork_language_server::VIEW_ASSIST),
        document,
        revision: session.revision(),
        point: session.cursor(),
        selection: None,
        presentation: 1,
        rows: (1..=10).map(|index| format!("Action {index}")).collect(),
        selected: Some(0),
        applying: false,
    };
    platform.shell_mut().set_source_choices(Some(choices));
    platform
        .shell_mut()
        .request_focus(retrowork_platform::FocusTarget::DocumentEditor);
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    let row = format!("{}9", scenarios::COMPLETION_ROW);
    let list = ui.visible(scenarios::SOURCE_CHOICES).unwrap();
    ui.wait_for("the tenth row below the viewport", |snapshot| {
        snapshot.find(&row).is_none_or(|row| row.visible.is_none())
    })
    .unwrap();
    ui.scroll_at(list.bounds.center(), 12).unwrap();
    let mark = ui.trace_mark().unwrap();
    ui.click(&row).unwrap();
    ui.expect_trace(mark, &[("ui.activate", &row)]).unwrap();

    ui.press_repeatedly("down", 9).unwrap();
    ui.expect_selected(&row, true).unwrap();
    ui.press_repeatedly("up", 9).unwrap();
    let first = format!("{}0", scenarios::COMPLETION_ROW);
    assert!(ui.visible(&first).unwrap().selected);
}

#[gpui::test]
fn project_replacement_preview_operates_the_checklist_and_diff(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    retrowork_projects::config::ProjectConfig::new(
        "replacement".into(),
        "projects.files".into(),
        Vec::new(),
    )
    .create(&root)
    .unwrap();
    let path = root.join("first.txt");
    fs::write(&path, "needle needle\n").unwrap();
    fs::write(root.join("second.txt"), "needle\n").unwrap();
    let mut driver = Headless::launch(cx, demo_platform(Path::new("packages"), None));
    driver.files = Some(root);
    let mut ui = Ui::new(&mut driver);
    ui.press("ctrl-o").unwrap();
    ui.choose_folder(Some(".")).unwrap();
    ui.expect_text_contains("status.message", "Opened").unwrap();

    ui.press("ctrl-shift-h").unwrap();
    ui.expect_focused("doc.project-search.query").unwrap();
    ui.type_text("needle").unwrap();
    ui.click("doc.project-replace.text").unwrap();
    ui.type_text("thread").unwrap();
    ui.click("doc.project-replace.preview").unwrap();
    ui.expect_text_contains("doc.project-replace.match.1", "needle\" → \"thread")
        .unwrap();
    ui.click("doc.project-search.include").unwrap();
    ui.type_text("first.txt").unwrap();
    ui.expect_absent("doc.project-replace.apply").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text_contains("doc.project-search.summary", "2 matches in 1 file")
        .unwrap();
    ui.expect_absent("doc.project-replace.file.3").unwrap();
    ui.click("doc.project-search.include").unwrap();
    ui.press("ctrl-a").unwrap();
    ui.press("backspace").unwrap();
    ui.expect_absent("doc.project-replace.apply").unwrap();
    ui.click("doc.project-replace.preview").unwrap();
    let diff = "doc.project-replace.diff.first.txt";
    for collapsed in [true, false] {
        let header = ui.visible(diff).unwrap().bounds;
        ui.click_at(header.x - 15., header.center().1).unwrap();
        ui.expect_selected(diff, collapsed).unwrap();
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), "needle needle\n");
    ui.click("doc.project-replace.cancel").unwrap();
    ui.expect_absent("doc.project-replace.apply").unwrap();
    ui.expect_focused("doc.project-replace.text").unwrap();
    let mark = ui.trace_mark().unwrap();
    ui.press("ctrl-shift-h").unwrap();
    ui.expect_trace(mark, &[("ui.activate", "key.ctrl-shift-h")])
        .unwrap();
    ui.press("enter").unwrap();
    ui.click("doc.project-replace.match.2").unwrap();
    ui.expect_selected("doc.project-replace.match.2", false)
        .unwrap();
    ui.click("doc.project-replace.file.3").unwrap();
    ui.expect_selected("doc.project-replace.match.4", false)
        .unwrap();
    scenarios::confirm_project_replacement(&mut ui).unwrap();
    ui.expect_text("status.message", "Applied project replacement in 1 file")
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "thread needle\n");
    ui.click("menu.edit").unwrap();
    ui.click("menu.edit.undo-project-replacement").unwrap();
    ui.expect_text("status.message", "Undid project replacement in 1 file")
        .unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), "needle needle\n");
}

#[gpui::test]
fn workspace_edit_preview_uses_the_real_apply_control(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let folder = fs::canonicalize(folder.path()).unwrap();
    let (mut platform, _) = rust_platform(&folder);
    let path = folder.join("workspace/greeter/src/lib.rs");
    let original = fs::read_to_string(&path).unwrap();
    let (entered, pause) = std::sync::mpsc::sync_channel(1);
    let (resume, released) = std::sync::mpsc::sync_channel(1);
    let released = std::sync::Mutex::new(released);
    let target = path.clone();
    platform.shell_mut().before_workspace_write(move |file| {
        if file == target {
            entered.send(()).map_err(std::io::Error::other)?;
            released
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .map_err(std::io::Error::other)?;
        }
        Ok(())
    });
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    scenarios::enlarge_edit_preview(&mut ui).unwrap();
    scenarios::prepare_workspace_rename(&mut ui, true).unwrap();
    ui.expect_text_contains("doc.source", "greeter::greeting")
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    ui.click("view.language-server.assist.preview.apply")
        .unwrap();
    pause.recv_timeout(Duration::from_secs(10)).unwrap();
    ui.expect_text("status.message", "Applying language edit…")
        .unwrap();
    ui.click("menu.view").unwrap();
    ui.expect_present("menu.view.toggle-left-dock").unwrap();
    ui.press("escape").unwrap();
    ui.expect_absent("menu.view.toggle-left-dock").unwrap();
    resume.send(()).unwrap();
    ui.expect_text("status.message", "Renamed `greeting` in 3 files")
        .unwrap();
    ui.expect_text_contains("doc.source", "greeter::salutation")
        .unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        original.replace("greeting", "salutation")
    );
}

/// A window with the finder fixture projects `alpha` and `beta` already open,
/// copied into `folder`.
fn finder_window(cx: &mut TestAppContext, folder: &Path) -> Headless {
    let fixtures = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/projects"
    ));
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(retrowork_file_finder::FileFinderModule)
        .build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    for (opened, name) in ["finder-alpha", "finder-beta"].into_iter().enumerate() {
        copy_dir(&fixtures.join(name), &folder.join(name));
        if name == "finder-alpha" {
            // Its ignore rule keeps this file out of version control.
            let ignored = folder.join(name).join("ignored.rs");
            fs::write(&ignored, "ignored source\n").unwrap();
            assert!(ignored.is_file());
        }
        let directory = serde_json::json!({"directory": folder.join(name)});
        platform
            .execute(
                &CommandId::literal(retrowork_projects::COMMAND_OPEN),
                Some(&directory),
            )
            .unwrap();
        let workspace = platform
            .services()
            .get::<retrowork_projects::ProjectWorkspace>()
            .unwrap();
        while workspace.open_projects().len() <= opened {
            platform.wait(Duration::from_millis(20));
            platform.pump();
        }
    }
    Headless::launch(cx, platform)
}

#[gpui::test]
fn file_finder_workflow_runs_by_keyboard_menu_and_pointer(cx: &mut TestAppContext) {
    // The finder reads directories and matches on its own thread.
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let mut window = finder_window(cx, folder.path());
    if let Err(error) = scenarios::search_and_open_files(&mut Ui::new(&mut window)) {
        panic!("the file finder workflow failed: {error}");
    }
}

#[gpui::test]
fn dropped_input_fails_the_file_finder_workflow(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    for (fault, expected) in [
        (Fault::DropKeyboard, "`doc.filter` to have keyboard focus"),
        (Fault::DropPointer, "doc.row.1"),
    ] {
        let folder = tempfile::tempdir().unwrap();
        let mut window = finder_window(cx, folder.path());
        let mut broken = Sabotage::new(&mut window, fault, Duration::from_millis(20));
        expect_failure(
            scenarios::search_and_open_files(&mut Ui::new(&mut broken)),
            expected,
        );
    }
}

/// A window with the editor and the finder, with `alpha`'s and `beta`'s
/// readers made long enough to jump within.
fn history_window(cx: &mut TestAppContext, folder: &Path) -> Headless {
    let mut window = finder_window(cx, folder);
    for name in ["alpha", "beta"] {
        let text: String = (1..=60)
            .map(|line| format!("{name} line {line}\n"))
            .collect();
        let reader = folder.join(format!("finder-{name}/src/reader.rs"));
        fs::write(reader, text).unwrap();
    }
    let mut ui = Ui::new(&mut window);
    scenarios::jump_between_readers(&mut ui).unwrap();
    window
}

#[gpui::test]
fn back_and_forward_walk_the_history_by_keyboard_and_menu(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let mut window = history_window(cx, folder.path());
    if let Err(error) = scenarios::walk_navigation_history(&mut Ui::new(&mut window)) {
        panic!("the navigation history workflow failed: {error}");
    }
}

#[gpui::test]
fn dropped_input_fails_the_navigation_history(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    for (fault, expected) in [
        (Fault::DropKeyboard, "`doc.position`"),
        (Fault::DropPointer, "`menu.go.forward`"),
        (
            Fault::MisaimPointer { dx: 0., dy: 40. },
            "`menu.go.forward`",
        ),
    ] {
        let folder = tempfile::tempdir().unwrap();
        let mut window = history_window(cx, folder.path());
        let mut broken = Sabotage::new(&mut window, fault, Duration::from_millis(20));
        expect_failure(
            scenarios::walk_navigation_history(&mut Ui::new(&mut broken)),
            expected,
        );
    }
}

/// A window with the editor, Projects and Cargo, and a copy of the
/// `workspace` fixture in `folder` already open.
fn cargo_window(cx: &mut TestAppContext, folder: &Path) -> Headless {
    configured_cargo_window(cx, folder, "")
}

/// [`cargo_window`] with `configurations` added to the project's shared file.
fn configured_cargo_window(
    cx: &mut TestAppContext,
    folder: &Path,
    configurations: &str,
) -> Headless {
    cargo_fixture_window(cx, folder, "workspace", configurations)
}

fn cargo_fixture_window(
    cx: &mut TestAppContext,
    folder: &Path,
    name: &str,
    configurations: &str,
) -> Headless {
    let fixture = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/projects"
    ))
    .join(name);
    let workspace = folder.join("fixtures").join(name);
    copy_dir(&fixture, &workspace);
    let shared = workspace.join(".retrowork/project.toml");
    let written = fs::read_to_string(&shared).unwrap() + configurations;
    fs::write(&shared, written).unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(retrowork_cargo::CargoModule)
        .build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    let directory = serde_json::json!({ "directory": workspace });
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_OPEN),
            Some(&directory),
        )
        .unwrap();
    let projects = platform
        .services()
        .get::<retrowork_projects::ProjectWorkspace>()
        .unwrap();
    while projects.project().is_none() || projects.is_discovering() {
        platform.wait(Duration::from_millis(20));
        platform.pump();
    }
    let mut driver = Headless::launch(cx, platform);
    driver.files = Some(folder.to_owned());
    driver
}

#[gpui::test]
fn cargo_tests_the_unsaved_edit_and_reruns_the_repair(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let mut window = cargo_fixture_window(cx, folder.path(), "test-names", "");
    scenarios::test_cargo_editor_revisions(&mut Ui::new(&mut window)).unwrap();
}

/// A run configuration may be named like the id of the built-in "Selected
/// target" choice; the palette must still tell their rows apart.
#[gpui::test]
fn palette_rows_stay_distinct_for_a_configuration_named_like_a_choice(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let mut window = configured_cargo_window(
        cx,
        folder.path(),
        "\n[[run]]\nname = \"selected-target\"\nunit = \"app\"\ntarget = \"bin:app\"\n",
    );
    let mut ui = Ui::new(&mut window);
    ui.allowing(Duration::from_secs(600), |ui| {
        ui.expect_text(scenarios::RUN_SELECTOR, "Selection: workspace")
    })
    .unwrap();
    let built_in = "palette.item.projects.select-run-configuration~selected-target";
    let configured = "palette.item.projects.select-run-configuration#1";
    for (row, selected, chosen) in [
        (
            configured,
            "selected-target",
            "Run configuration: selected-target",
        ),
        (
            built_in,
            "Selection: workspace",
            "Run configuration follows the selection: workspace",
        ),
    ] {
        ui.press("ctrl-shift-p").unwrap();
        ui.type_text("run configuration").unwrap();
        // Each snapshot is validated, so duplicate row ids fail here.
        for (row, label) in [
            (built_in, "Selection: workspace"),
            (configured, "selected-target"),
        ] {
            let path = format!("Run › Run Configuration: {label}");
            ui.wait_for(&path, |snapshot| {
                snapshot.find(row).is_some_and(|node| node.label == path)
            })
            .unwrap();
        }
        let mark = ui.trace_mark().unwrap();
        ui.click(row).unwrap();
        ui.expect_trace(
            mark,
            &[("ui.activate", row), ("configuration.selected", chosen)],
        )
        .unwrap();
        ui.expect_text(scenarios::RUN_SELECTOR, selected).unwrap();
    }
}

#[gpui::test]
fn run_selectors_keep_duplicate_choice_ids_distinct(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let mut window = configured_cargo_window(
        cx,
        folder.path(),
        r#"
[[run]]
name = "selected-target"
unit = "app"
target = "bin:app"

[[run]]
name = "selected-target#1"
unit = "app"
target = "bin:app"
"#,
    );
    let mut ui = Ui::new(&mut window);
    let selector = scenarios::RUN_SELECTOR;
    ui.allowing(Duration::from_secs(600), |ui| {
        ui.expect_text(selector, "Selection: workspace")
    })
    .unwrap();

    for (opener, control, choice, chosen, selected) in [
        (
            "menu.run",
            "menu.run.run-configuration",
            "selected-target#2",
            "Run configuration: selected-target",
            "selected-target",
        ),
        (
            selector,
            selector,
            "selected-target",
            "Run configuration follows the selection: workspace",
            "Selection: workspace",
        ),
    ] {
        ui.click(opener).unwrap();
        for (suffix, label) in [
            ("selected-target", "Selection: workspace"),
            ("selected-target#2", "selected-target"),
            ("selected-target#1", "selected-target#1"),
        ] {
            let row = format!("{control}.{suffix}");
            let node = ui.visible(&row).unwrap();
            assert_eq!(node.label.trim_start_matches('✓').trim(), label);
        }
        let mark = ui.trace_mark().unwrap();
        ui.click(&format!("{control}.{choice}")).unwrap();
        ui.expect_trace(
            mark,
            &[("ui.activate", control), ("configuration.selected", chosen)],
        )
        .unwrap();
        ui.expect_text(selector, selected).unwrap();
    }
}

#[gpui::test]
fn cursor_menu_and_cross_project_rerun_use_the_workbench_controls(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let fixtures = folder.path().join("fixtures");
    let (platform, _) = rust_platform(&fixtures);
    copy_dir(
        Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/projects/test-names"
        )),
        &fixtures.join("test-names"),
    );
    let mut window = Headless::launch(cx, platform);
    window.files = Some(folder.path().to_owned());
    (scenarios::find(scenarios::CURSOR_RUN).unwrap().run)(&mut Ui::new(&mut window)).unwrap();
}

#[gpui::test]
fn project_popup_dismisses_when_its_task_finishes(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let (platform, _) = rust_platform(&folder.path().join("fixtures"));
    let mut window = Headless::launch(cx, platform);
    window.files = Some(folder.path().to_owned());
    let mut ui = Ui::new(&mut window);
    scenarios::open_workspace_main(&mut ui).unwrap();
    scenarios::close_running_project_reason(&mut ui).unwrap();
}

#[gpui::test]
fn cargo_actions_are_configured_and_tests_inspected_through_the_controls(cx: &mut TestAppContext) {
    // Cargo builds and runs the fixture's tests in real processes.
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let mut window = cargo_window(cx, folder.path());
    if let Err(error) = scenarios::configure_cargo_and_inspect_tests(&mut Ui::new(&mut window)) {
        panic!("the Cargo configuration workflow failed: {error}");
    }
}

#[gpui::test]
fn dropped_input_fails_the_cargo_configuration_workflow(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    for (fault, expected) in [
        (
            Fault::DropKeyboard,
            "`dock.bottom.tab.projects.tests` selected = true",
        ),
        (
            Fault::DropPointer,
            "`view.projects.tree.node.p1/unit:checks` selected = true",
        ),
    ] {
        let folder = tempfile::tempdir().unwrap();
        let mut window = cargo_window(cx, folder.path());
        let mut broken = Sabotage::new(&mut window, fault, Duration::from_millis(20));
        expect_failure(
            scenarios::configure_cargo_and_inspect_tests(&mut Ui::new(&mut broken)),
            expected,
        );
    }
}

#[gpui::test]
fn commands_act_on_the_cursor_the_editor_shows(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.rs");
    fs::write(&path, "fn main() {}\nlet value = 1;\n").unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .build();
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        path.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.source", "fn main() {}").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("down").unwrap();
    for _ in 0..4 {
        ui.press("right").unwrap();
    }
    ui.expect_text_contains("doc.position", "Ln 2, Col 5")
        .unwrap();
    let session = driver.cx.read(|cx| {
        let platform = driver.workbench.read(cx).platform();
        let document = platform.shell().active_document().unwrap();
        document.provider.session().unwrap()
    });
    // A cursor update the session missed, as a reveal can leave it.
    session.set_cursor(retrowork_platform::TextPoint::new(1, 1));
    driver.frame();
    assert_eq!(session.cursor(), retrowork_platform::TextPoint::new(2, 5));
}

/// Opens each of `files` as a source document in a platform that has the
/// editor and the workbench's settings, reading user settings from `settings`.
fn editing_platform(settings: &Path, files: &[&Path]) -> Platform {
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(retrowork_workbench::views::WorkbenchModule)
        .user_settings(settings)
        .build();
    for path in files {
        platform.shell_mut().open_document(
            retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
            path.to_str().unwrap(),
        );
        platform.flush_requests().unwrap();
    }
    platform
}

#[gpui::test]
fn tab_and_enter_insert_the_indentation_in_effect(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let settings = directory.path().join("settings.toml");
    fs::write(&settings, "[editor]\ntab-width = 2\n").unwrap();
    let project = directory.path().join("project");
    let hard = project.join("hard");
    let wide = project.join("wide");
    fs::create_dir_all(&hard).unwrap();
    fs::create_dir_all(&wide).unwrap();
    fs::write(hard.join("rustfmt.toml"), "hard_tabs = true\n").unwrap();
    fs::write(wide.join(".editorconfig"), "[*.rs]\nindent_size = 3\n").unwrap();
    let files = [
        project.join("plain.rs"),
        hard.join("hard.rs"),
        wide.join("wide.rs"),
    ];
    for file in &files {
        fs::write(file, "").unwrap();
    }
    let platform = editing_platform(&settings, &files.each_ref().map(|file| file.as_path()));
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    let tab = |file: &Path| format!("doc.tab.projects.source:{}", file.display());

    // The settings: two spaces. Enter after a brace indents one level and
    // Tab adds another.
    ui.click(&tab(&files[0])).unwrap();
    ui.expect_text("doc.indentation", "Spaces: 2 (settings)")
        .unwrap();
    scenarios::indent_after_brace(&mut ui, "fn f() {", "  ", "    ").unwrap();
    ui.expect_text_contains("doc.position", "Spaces: 2")
        .unwrap();

    // A rustfmt.toml that asks for hard tabs overrides the spaces setting.
    ui.click(&tab(&files[1])).unwrap();
    ui.expect_text("doc.indentation", "Tabs: 2 (rustfmt.toml)")
        .unwrap();
    scenarios::indent_after_brace(&mut ui, "fn f() {", "\t", "\t\t").unwrap();

    // An .editorconfig width overrides the setting's width.
    ui.click(&tab(&files[2])).unwrap();
    ui.expect_text("doc.indentation", "Spaces: 3 (.editorconfig)")
        .unwrap();
    scenarios::indent_after_brace(&mut ui, "fn f() {", "   ", "      ").unwrap();
}

/// Waits for `condition`, which depends on a settings file being read in the
/// background.
fn wait_until(driver: &mut Headless, what: &str, condition: impl Fn(&mut Headless) -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !condition(driver) {
        assert!(std::time::Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(20));
        driver.frame();
    }
}

fn theme_is_dark(driver: &mut Headless) -> bool {
    driver.cx.read(|cx| {
        use gpui::component::ActiveTheme as _;
        cx.theme().is_dark()
    })
}

#[gpui::test]
fn the_theme_font_and_tab_width_settings_apply_to_open_editors_without_restart(
    cx: &mut TestAppContext,
) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let settings = directory.path().join("settings.toml");
    let file = directory.path().join("main.rs");
    fs::write(&file, "fn main() {}\n").unwrap();
    let platform = editing_platform(&settings, &[&file]);
    let mut driver = Headless::launch(cx, platform);
    Ui::new(&mut driver)
        .expect_text("doc.indentation", "Spaces: 4 (settings)")
        .unwrap();
    assert!(!theme_is_dark(&mut driver), "the default theme is light");
    let rows = |driver: &mut Headless| {
        let snapshot = driver.snapshot().unwrap();
        snapshot.text("doc.font").unwrap().to_owned()
    };
    let default_rows = rows(&mut driver);
    assert!(default_rows.contains("13px, rows 20px"), "{default_rows}");
    let light_chrome = driver.cx.read(|cx| {
        use gpui::component::ActiveTheme as _;
        cx.theme().tab_bar
    });

    fs::write(
        &settings,
        "[workbench]\ntheme = \"dark\"\n\n[editor]\nfont-size = 20\nfont-family = \"Noto Sans Mono\"\ntab-width = 8\ninsert-spaces = false\n",
    )
    .unwrap();
    wait_until(&mut driver, "the dark theme applies", theme_is_dark);
    wait_until(&mut driver, "the editor settings apply", |driver| {
        rows(driver).contains("Noto Sans Mono 20px, rows 30px")
    });
    Ui::new(&mut driver)
        .expect_text("doc.indentation", "Tabs: 8 (settings)")
        .unwrap();
    let dark_chrome = driver.cx.read(|cx| {
        use gpui::component::ActiveTheme as _;
        cx.theme().tab_bar
    });
    assert_ne!(light_chrome, dark_chrome);

    // A value the setting refuses leaves everything as it was.
    fs::write(&settings, "[workbench]\ntheme = \"purple\"\n").unwrap();
    wait_until(&mut driver, "the file is refused", |driver| {
        driver.cx.read(|cx| {
            !driver
                .workbench
                .read(cx)
                .platform()
                .settings()
                .problems()
                .is_empty()
        })
    });
    assert!(theme_is_dark(&mut driver));

    // Following the system, which the test window reports as light.
    fs::write(&settings, "[workbench]\ntheme = \"system\"\n").unwrap();
    wait_until(&mut driver, "the theme follows the system", |driver| {
        !theme_is_dark(driver)
    });
    fs::write(&settings, "[workbench]\ntheme = \"dark\"\n").unwrap();
    wait_until(&mut driver, "the dark theme applies again", theme_is_dark);
    fs::write(&settings, "[workbench]\ntheme = \"light\"\n").unwrap();
    wait_until(&mut driver, "the light theme applies", |driver| {
        !theme_is_dark(driver)
    });
}

/// A platform whose only source document is `path`.
fn platform_with_source(path: &Path) -> Platform {
    let platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(LogsModule)
        .build();
    open_test_source(platform, path)
}

/// Opens the source before the test launches the window.
fn open_test_source(mut platform: Platform, path: &Path) -> Platform {
    platform.shell_mut().open_document(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        path.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    platform
}

#[gpui::test]
fn find_and_replace_search_the_source_by_keyboard_and_pointer(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.txt");
    fs::write(&path, "one two\nTwo two three\nthree_two two\n").unwrap();
    let mut driver = Headless::launch(cx, platform_with_source(&path));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("doc.source", "one two").unwrap();
    scenarios::find_and_replace_in_active_source(&mut ui).unwrap();
}

#[gpui::test]
fn dropped_find_navigation_leaves_the_match_unchanged(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.txt");
    fs::write(&path, "one two\n").unwrap();
    let mut driver = Headless::launch(cx, platform_with_source(&path));
    scenarios::prepare_find_matches(&mut Ui::new(&mut driver)).unwrap();

    let mut broken = Sabotage::new(&mut driver, Fault::DropKeyboard, Duration::from_millis(20));
    expect_failure(
        scenarios::step_through_matches(&mut Ui::new(&mut broken)),
        "timed out waiting for `doc.find.count` to read \"2/7\"",
    );

    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.find.count", "1/7").unwrap();
    scenarios::step_through_matches(&mut ui).unwrap();
}

/// A window with an editable source named `main.rs` in `folder`.
fn palette_window(cx: &mut TestAppContext, folder: &Path) -> Headless {
    let path = folder.join("main.rs");
    fs::write(&path, "fn main() {}\n").unwrap();
    let platform = build_platform(&Options {
        samples: true,
        ..Options::default()
    });
    let mut driver = Headless::launch(cx, open_test_source(platform, &path));
    Ui::new(&mut driver)
        .expect_text_contains("doc.source", "fn main()")
        .unwrap();
    driver
}

#[gpui::test]
fn close_commands_are_disabled_in_an_empty_workbench(cx: &mut TestAppContext) {
    let packages = sample_packages();
    let mut driver = Headless::launch(cx, demo_platform(packages.path(), None));
    let mut ui = Ui::new(&mut driver);
    scenarios::close_commands_without_a_target(&mut ui).unwrap();
    scenarios::commands_without_output_or_source(&mut ui).unwrap();
}

/// A turning spinner asks for frames forever, so a native test would never
/// see the screen catch up with the frame it compares. Automation stills it.
#[gpui::test]
fn automation_draws_a_spinning_status_still(cx: &mut TestAppContext) {
    struct Spinning;
    impl Module for Spinning {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.spinning", "Spinning", semver::Version::new(1, 0, 0))
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.status_indicator(Some("test.spinning"), None, |_| {
                let mut label = retrowork_platform::StatusLabel::new("Waiting");
                label.progress = Some(retrowork_platform::StatusProgress::Unknown);
                Some(label)
            });
            Ok(())
        }
    }
    let platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(Spinning)
        .build();
    let mut driver = Headless::launch(cx, platform);
    // Counts the frames that one fresh draw asks for.
    let frames_requested = |driver: &mut Headless| {
        driver.cx.run_until_parked();
        driver
            .cx
            .update_window(driver.window, |_, window, cx| {
                window.simulate_next_frame(cx);
                window.refresh();
                window.draw(cx).clear(cx);
                window.simulate_next_frame(cx)
            })
            .unwrap()
    };
    assert!(frames_requested(&mut driver) > 0);

    driver
        .cx
        .update(retrowork_workbench::automation::reduce_motion);
    assert_eq!(frames_requested(&mut driver), 0);
    Ui::new(&mut driver)
        .expect_text("test.spinning", "Waiting")
        .unwrap();
}

#[gpui::test]
fn palette_shortcut_reopens_after_escape_before_the_next_frame_callback(cx: &mut TestAppContext) {
    const QUERY: &str = scenarios::PALETTE_QUERY;
    const CLOSE: &str = "palette.item.workbench.close-document";
    let packages = sample_packages();
    let mut driver = Headless::launch(cx, demo_platform(packages.path(), None));
    let mut ui = Ui::new(&mut driver);
    ui.press("ctrl-shift-p").unwrap();
    ui.expect_focused(QUERY).unwrap();
    ui.type_text("close document").unwrap();
    let mark = ui.trace_mark().unwrap();
    ui.click(CLOSE).unwrap();
    ui.expect_trace(mark, &[("palette.refused", CLOSE)])
        .unwrap();

    // GPUI can redraw for the second key before delivering next-frame callbacks.
    driver.events().simulate_keystrokes("escape ctrl-shift-p");

    let mut ui = Ui::new(&mut driver);
    ui.expect_trace(
        mark,
        &[
            ("dialog.closed", "palette"),
            ("ui.activate", "key.ctrl-shift-p"),
            ("dialog.opened", "palette"),
        ],
    )
    .unwrap();
    ui.expect_focused(QUERY).unwrap();
    ui.expect_text(QUERY, "").unwrap();
}

#[gpui::test]
fn top_components_requires_an_active_log_in_the_menu_and_palette(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let packages = sample_packages();
    let package = packages.path().join("sample-top-components");
    fs::create_dir(&package).unwrap();
    fs::copy(
        packages_dir().join("sample-top-components/package.toml"),
        package.join("package.toml"),
    )
    .unwrap();
    // Availability only needs the package to activate. No process is invoked.
    fs::copy("/bin/true", package.join("retrowork-plugin-sample")).unwrap();
    let source = packages.path().join("main.rs");
    fs::write(&source, "fn main() {}\n").unwrap();
    let platform = demo_platform(packages.path(), None);
    let mut driver = Headless::launch(cx, open_test_source(platform, &source));
    scenarios::top_components_availability(&mut Ui::new(&mut driver)).unwrap();
}

struct ShortcutFixture;

impl Module for ShortcutFixture {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(
            "test.shortcut",
            "Shortcut Fixture",
            semver::Version::new(1, 0, 0),
        )
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.register_command(
            retrowork_platform::CommandDefinition::new(
                CommandId::literal("test.shortcut-variant"),
                "Shortcut Variant",
                |cx| {
                    let message = cx.string_arg("message")?.to_owned();
                    cx.shell.set_status(message);
                    Ok(())
                },
            )
            .requires_arguments(),
        )?;
        cx.status_menu(None, MenuId::literal(MENU_TOOLS), |_| {
            Some(retrowork_platform::StatusLabel::new("Shortcut tools"))
        })
    }
}

#[gpui::test]
fn shortcut_menu_scope_and_palette_arguments_follow_the_effective_map(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("source.txt");
    fs::write(&source, "Some text").unwrap();
    fs::write(
        fixture.path().join("keymap.toml"),
        r#"workbench."workbench.show-shortcuts" = "f01"
editor."workbench.show-shortcuts" = false
workbench."test.shortcut-variant" = { key = "f8", args = { message = "Arguments received" } }
workbench."test.shortcut-variant" = "f9"
"#,
    )
    .unwrap();
    let platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(ShortcutFixture)
        .user_settings(fixture.path().join("settings.toml"))
        .build();
    let mut driver = Headless::launch(cx, open_test_source(platform, &source));
    let mut ui = Ui::new(&mut driver);

    ui.click("doc.source").unwrap();
    ui.expect_focused("doc.source").unwrap();
    ui.click("status.item.0").unwrap();
    ui.wait_for("the Editor menu without a shortcut", |snapshot| {
        snapshot
            .find("menu.tools.keyboard-shortcuts")
            .is_some_and(|item| item.value.is_none())
    })
    .unwrap();
    ui.press("escape").unwrap();
    ui.expect_focused("doc.source").unwrap();

    ui.click("menu.tools").unwrap();
    ui.click("menu.tools.keyboard-shortcuts").unwrap();
    ui.expect_text_contains("doc.keymap-problem.0", "keymap.toml:1:")
        .unwrap();
    ui.expect_text_contains("doc.keymap-problem.0", "f01")
        .unwrap();
    ui.expect_text_contains("doc.keymap-problem.1", "keymap.toml:4:")
        .unwrap();
    ui.expect_text_contains("doc.keymap-problem.1", "requires arguments")
        .unwrap();
    ui.click("status.item.0").unwrap();
    ui.expect_text("menu.tools.keyboard-shortcuts", "Ctrl+Alt+Shift+K")
        .unwrap();
    ui.press("escape").unwrap();

    let mark = ui.trace_mark().unwrap();
    ui.press("f8").unwrap();
    ui.expect_trace(mark, &[("command.executed", "test.shortcut-variant")])
        .unwrap();
    ui.expect_text("status.message", "Arguments received")
        .unwrap();
    ui.press("ctrl-shift-p").unwrap();
    ui.expect_focused("palette.query").unwrap();
    ui.type_text("Shortcut Variant").unwrap();
    ui.expect_text("palette.item.test.shortcut-variant", "F8")
        .unwrap();
    let mark = ui.trace_mark().unwrap();
    ui.press("enter").unwrap();
    ui.expect_trace(mark, &[("command.executed", "test.shortcut-variant")])
        .unwrap();
}

#[gpui::test]
fn open_keymap_refuses_a_non_utf8_path_without_opening_a_lossy_alias(cx: &mut TestAppContext) {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};

    cx.background_executor.allow_parking();
    let fixture = tempfile::tempdir().unwrap();
    let config = fixture.path().join(OsStr::from_bytes(b"config-\xff"));
    let alias = fixture.path().join("config-\u{fffd}");
    fs::create_dir(&alias).unwrap();
    fs::write(alias.join("keymap.toml"), "# wrong file").unwrap();
    let platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .user_settings(config.join("settings.toml"))
        .build();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.press("ctrl-alt-shift-k").unwrap();
    ui.click("doc.open-keymap").unwrap();
    ui.expect_text_contains("status.message", "the editor requires a UTF-8 path")
        .unwrap();
    assert!(scenarios::source_tabs(&mut ui).unwrap().is_empty());
    assert!(!config.exists());
}

#[gpui::test]
fn command_palette_runs_commands_by_keyboard_and_pointer(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let mut driver = palette_window(cx, directory.path());
    if let Err(error) = scenarios::run_commands_from_the_palette(&mut Ui::new(&mut driver)) {
        panic!("the command palette workflow failed: {error}");
    }
}

#[gpui::test]
fn dropped_input_fails_the_command_palette(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    for (fault, expected) in [
        (Fault::DropKeyboard, "`palette.query`"),
        (Fault::DropTypedText, "`palette.query`"),
        (Fault::DropPointer, "palette.item.editor.duplicate-line"),
        // One row lower: another entry, or none, takes the click.
        (
            Fault::MisaimPointer { dx: 0., dy: 32. },
            "palette.item.editor.duplicate-line",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let mut driver = palette_window(cx, directory.path());
        scenarios::prepare_line_source(&mut Ui::new(&mut driver)).unwrap();
        let mut broken = Sabotage::new(&mut driver, fault, Duration::from_millis(20));
        expect_failure(
            scenarios::pick_palette_rows(&mut Ui::new(&mut broken)),
            expected,
        );
    }
}

#[gpui::test]
fn command_palette_lists_every_registered_command(cx: &mut TestAppContext) {
    let packages = sample_packages();
    let platform = demo_platform(packages.path(), None);
    let registered: Vec<_> = (platform.contributions().commands())
        .map(|spec| spec.id.clone())
        .collect();
    let listed = platform.palette_commands();
    for command in &registered {
        assert!(
            listed.iter().any(|entry| &entry.command == command),
            "{command} is not listed"
        );
    }
    let ids: std::collections::BTreeSet<_> = listed.iter().map(|entry| &entry.id).collect();
    assert_eq!(ids.len(), listed.len(), "entry ids must be unique");
    let total = listed.len();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.press("ctrl-shift-p").unwrap();
    ui.expect_text("palette.count", &format!("{total} of {total} commands"))
        .unwrap();
}

#[gpui::test]
fn line_commands_and_bracket_matching_work_by_keyboard_and_pointer(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("main.rs");
    fs::write(&path, "fn main() {}\n").unwrap();
    let platform = open_test_source(build_platform(&Options::default()), &path);
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("doc.source", "fn main()").unwrap();
    scenarios::edit_lines(&mut ui).unwrap();
    scenarios::type_rust_and_match_brackets(&mut ui).unwrap();
}

#[gpui::test]
fn sample_language_pairs_and_comments_through_editor_input(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(scenarios::SAMPLE_SOURCE);
    fs::write(&path, "start").unwrap();
    let platform = open_test_source(
        build_platform(&Options {
            samples: true,
            ..Options::default()
        }),
        &path,
    );
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    scenarios::type_sample_language(&mut ui).unwrap();
    scenarios::comment_sample_language(&mut ui).unwrap();
    ui.press("ctrl-shift-c").unwrap();
    ui.expect_text("doc.source", "<item>").unwrap();
}

struct RustAliasAdapter;

impl Module for RustAliasAdapter {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(
            "test.rust-alias",
            "Rust alias",
            semver::Version::new(0, 1, 0),
        )
        .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
        .depends_on(Dependency::literal(retrowork_rust::MODULE_ID, "^0.1"))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        use retrowork_editor::{SourceLanguage, SourceLanguages};
        cx.require_service::<SourceLanguages>()?.register(
            cx,
            SourceLanguage {
                name: "rs",
                extensions: &["other"],
                line_comment: Some("#"),
                closing_pairs: &[],
                match_brackets: false,
            },
        )
    }
}

#[gpui::test]
fn rust_pairing_survives_switching_to_a_file_claimed_by_an_alias(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let main = directory.path().join("main.rs");
    let other = directory.path().join("notes.other");
    fs::write(&main, "fn main").unwrap();
    fs::write(&other, "notes").unwrap();
    let platform = rust_modules().module(RustAliasAdapter).build();
    let platform = open_test_source(open_test_source(platform, &other), &main);
    let main_tab = format!("doc.tab.projects.source:{}", main.display());
    let other_tab = format!("doc.tab.projects.source:{}", other.display());
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.language", "rust").unwrap();
    ui.click(&other_tab).unwrap();
    ui.expect_text("doc.source", "notes").unwrap();
    ui.click(&main_tab).unwrap();
    ui.click("doc.source").unwrap();
    ui.press("end").unwrap();
    ui.type_text("(").unwrap();
    ui.expect_text("doc.source", "fn main()").unwrap();
    ui.click(&other_tab).unwrap();
    ui.expect_text("doc.language", "").unwrap();
}

/// Selects the first of three Rust lines, which reads `text`, with Shift+Down
/// from its start, or with Shift+Up from the start of the second line. The
/// selection then ends at the start of a line, and the caret is at its end or,
/// when `reversed`, at its start.
fn select_first_line(ui: &mut Ui<'_>, reversed: bool, text: &str) {
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    if reversed {
        ui.press("down").unwrap();
        ui.press("shift-up").unwrap();
    } else {
        ui.press("shift-down").unwrap();
    }
    ui.expect_text("doc.selection", text).unwrap();
}

/// Indent and Outdent leave a line alone that the selection only ends before,
/// keep the selection on the same text and its direction, and are one undo each.
#[gpui::test]
fn indent_and_outdent_skip_the_line_a_selection_ends_before(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("main.rs");
    fs::write(&path, "alpha\nbeta\ngamma\n").unwrap();
    let mut driver = Headless::launch(cx, platform_with_source(&path));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("doc.source", "alpha").unwrap();
    let document = |ui: &mut Ui<'_>, text: &str| {
        ui.press("ctrl-a").unwrap();
        ui.expect_text("doc.selection", text).unwrap();
    };
    for reversed in [false, true] {
        select_first_line(&mut ui, reversed, "alpha\n");
        ui.press("alt-shift-right").unwrap();
        // The selection keeps its text, and so its end at the start of line 2.
        ui.expect_text("doc.selection", "alpha\n").unwrap();
        document(&mut ui, "    alpha\nbeta\ngamma\n");
        select_first_line(&mut ui, reversed, "    alpha\n");
        ui.press("alt-shift-left").unwrap();
        ui.expect_text("doc.selection", "alpha\n").unwrap();
        // Shift+Down moves the caret: from the end of the selection it adds
        // the next line, from the start it shrinks the selection to nothing.
        ui.press("shift-down").unwrap();
        let moved = if reversed { "" } else { "alpha\nbeta\n" };
        ui.expect_text("doc.selection", moved).unwrap();
        document(&mut ui, "alpha\nbeta\ngamma\n");
        // One undo reverts the Outdent and one more the Indent.
        ui.press("ctrl-z").unwrap();
        document(&mut ui, "    alpha\nbeta\ngamma\n");
        ui.press("ctrl-z").unwrap();
        document(&mut ui, "alpha\nbeta\ngamma\n");
        ui.expect_text("doc.save-state", "Saved").unwrap();
    }
}

#[gpui::test]
fn toggle_comment_is_refused_for_a_document_without_a_comment_token(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.txt");
    fs::write(&path, "one\ntwo\n").unwrap();
    let mut driver = Headless::launch(cx, platform_with_source(&path));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("doc.source", "one").unwrap();
    scenarios::refuse_comment_without_token(&mut ui).unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
    // The other line commands do not need a comment token.
    ui.press("ctrl-e").unwrap();
    ui.expect_text("doc.source", "two").unwrap();
    ui.expect_text("doc.save-state", "Modified").unwrap();
}

#[gpui::test]
fn a_read_only_source_refuses_the_line_commands(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("main.rs");
    fs::write(&path, "one\ntwo\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    let mut driver = Headless::launch(cx, platform_with_source(&path));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.save-state", "Read-only file").unwrap();
    ui.click("menu.edit").unwrap();
    for item in [
        "toggle-comment",
        "indent",
        "outdent",
        "duplicate-line",
        "move-line-up",
        "move-line-down",
        "delete-line",
    ] {
        let node = ui.visible(&format!("menu.edit.{item}")).unwrap();
        assert!(
            node.disabled_reason
                .is_some_and(|reason| reason.contains("read-only")),
            "{item} must say why it is unavailable"
        );
    }
    ui.press("escape").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-e").unwrap();
    ui.expect_text_contains("status.message", "read-only")
        .unwrap();
    ui.press("ctrl-a").unwrap();
    ui.expect_text("doc.selection", "one\ntwo\n").unwrap();
}

#[gpui::test]
fn a_read_only_source_offers_find_but_not_replace(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.txt");
    fs::write(&path, "one two\nTwo two three\nthree_two two\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    let mut driver = Headless::launch(cx, platform_with_source(&path));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.save-state", "Read-only file").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-h").unwrap();
    ui.expect_text_contains("status.message", "read-only")
        .unwrap();
    ui.expect_absent("doc.find.replacement").unwrap();
    ui.click("menu.edit").unwrap();
    let replace = ui.visible("menu.edit.replace").unwrap();
    assert!(
        replace
            .disabled_reason
            .is_some_and(|reason| reason.contains("read-only")),
        "Replace must say why it is unavailable"
    );
    ui.press("escape").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-f").unwrap();
    ui.expect_focused("doc.find.query").unwrap();
    ui.type_text("two").unwrap();
    ui.expect_text("doc.find.count", "1/5").unwrap();
    ui.expect_absent("doc.find.replacement").unwrap();
    ui.press("escape").unwrap();
    ui.expect_focused("doc.source").unwrap();
    ui.press("ctrl-g").unwrap();
    ui.type_text("3:4").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text_contains("doc.position", "Ln 3, Col 4")
        .unwrap();
    ui.expect_text("doc.save-state", "Read-only file").unwrap();
}

#[gpui::test]
fn go_to_line_counts_columns_like_the_editor_with_carriage_returns(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.txt");
    // Line 1 holds a lone carriage return; line 2 ends in CRLF.
    fs::write(&path, b"a\rb\nab\r\nz").unwrap();
    let mut driver = Headless::launch(cx, platform_with_source(&path));
    let mut ui = Ui::new(&mut driver);
    ui.expect_present("doc.source").unwrap();
    ui.click("doc.source").unwrap();
    for (typed, place) in [("1:4", "Ln 1, Col 4"), ("2:3", "Ln 2, Col 3")] {
        ui.press("ctrl-g").unwrap();
        ui.type_text(typed).unwrap();
        ui.press("enter").unwrap();
        ui.expect_absent("doc.goto.line").unwrap();
        ui.expect_text_contains("doc.position", place).unwrap();
    }
    for (typed, refused) in [
        ("1:5", "Column 5 is outside line 1"),
        ("2:4", "Column 4 is outside line 2"),
    ] {
        ui.press("ctrl-g").unwrap();
        ui.type_text(typed).unwrap();
        ui.press("enter").unwrap();
        ui.expect_text_contains("doc.goto.message", refused)
            .unwrap();
        ui.press("escape").unwrap();
    }
}

#[gpui::test]
fn replace_all_refuses_a_result_larger_than_a_source_may_be(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("big.txt");
    // 3.3 MB; replacing each line's ten letters by twenty would exceed 4 MiB.
    fs::write(&path, "aaaaaaaaaa\n".repeat(300_000)).unwrap();
    let mut driver = Headless::launch(cx, platform_with_source(&path));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.source", "aaaaaaaaaa").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-h").unwrap();
    ui.type_text("aaaaaaaaaa").unwrap();
    ui.click("doc.find.replacement").unwrap();
    ui.type_text("bbbbbbbbbbbbbbbbbbbb").unwrap();
    // The editor component's own search, then a regular expression.
    for regex in [false, true] {
        if regex {
            ui.click("doc.find.regex").unwrap();
            ui.click("doc.find.query").unwrap();
            ui.press("ctrl-a").unwrap();
            ui.type_text("a{10}").unwrap();
        }
        ui.expect_text_contains("doc.find.count", "1/").unwrap();
        ui.click("doc.find.replace-all").unwrap();
        ui.expect_text_contains("doc.find.message", "larger than 4 MiB")
            .unwrap();
        ui.expect_text("doc.save-state", "Saved").unwrap();
        ui.expect_text("doc.source", "aaaaaaaaaa").unwrap();
    }
}

#[gpui::test]
fn go_to_line_counts_a_carriage_return_that_ends_the_text(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.txt");
    // No line feed follows the carriage return, so it is a character.
    fs::write(&path, b"ab\r").unwrap();
    let mut driver = Headless::launch(cx, platform_with_source(&path));
    let mut ui = Ui::new(&mut driver);
    ui.expect_present("doc.source").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-g").unwrap();
    ui.type_text("1:4").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text_contains("doc.position", "Ln 1, Col 4")
        .unwrap();
    ui.press("ctrl-g").unwrap();
    ui.type_text("1:5").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text_contains("doc.goto.message", "Column 5 is outside line 1")
        .unwrap();
}

#[gpui::test]
fn replace_refuses_a_result_larger_than_a_source_may_be(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("full.txt");
    // Two bytes below the 4 MiB limit: a longer replacement for `Z` cannot fit.
    let text = format!("{}Z\n", "aaaaaaaaaa\n".repeat(381_300));
    fs::write(&path, text).unwrap();
    let mut driver = Headless::launch(cx, platform_with_source(&path));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.source", "aaaaaaaaaa").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-h").unwrap();
    ui.type_text("Z").unwrap();
    ui.click("doc.find.replacement").unwrap();
    ui.type_text("bbbbbbbbbb").unwrap();
    // The editor component's own search, then a regular expression.
    for regex in [false, true] {
        if regex {
            ui.click("doc.find.regex").unwrap();
        }
        ui.expect_text("doc.find.count", "1/1").unwrap();
        ui.click("doc.find.replace").unwrap();
        ui.expect_text_contains("doc.find.message", "Replace would make")
            .unwrap();
        ui.expect_text("doc.save-state", "Saved").unwrap();
        ui.expect_text("doc.selection", "Z").unwrap();
    }
}

/// A tree and a list whose context menus run one command each. The tree's
/// command reports the selected node and refuses node `b`; the list's
/// reports the selected row.
struct ContextPlugin;

/// What the test views have selected.
#[derive(Default)]
struct ContextSelection {
    node: std::cell::RefCell<Option<String>>,
    row: std::cell::Cell<Option<usize>>,
}

struct ContextTree(Rc<ContextSelection>);

impl ViewProvider for ContextTree {
    fn content(&self, _: &Shell) -> ViewContent {
        let leaf = |id: &str| retrowork_platform::TreeNode {
            status: None,
            kind: None,
            id: id.into(),
            label: format!("Node {id}"),
            children: Vec::new(),
            is_folder: false,
            expanded: false,
        };
        ViewContent::Tree(retrowork_platform::TreeModel {
            roots: vec![leaf("a"), leaf("b")],
            selected: self.0.node.borrow().clone(),
            ..Default::default()
        })
    }

    fn handle(
        &self,
        event: retrowork_platform::ViewEvent,
        _: &mut retrowork_platform::CommandContext<'_>,
    ) -> Result<(), retrowork_platform::CommandError> {
        if let retrowork_platform::ViewEvent::TreeSelect(node) = event {
            *self.0.node.borrow_mut() = Some(node);
        }
        Ok(())
    }
}

struct ContextList(Rc<ContextSelection>);

impl ViewProvider for ContextList {
    fn content(&self, _: &Shell) -> ViewContent {
        let row = |text: &str| retrowork_platform::TableRow {
            kind: None,
            cells: vec![text.into()],
            tone: Tone::Normal,
        };
        ViewContent::Table(retrowork_platform::TableModel {
            columns: vec![retrowork_platform::TableColumn {
                title: "Row".into(),
                width: None,
            }],
            rows: Rc::new(vec![row("first"), row("second")]),
            selected: self.0.row.get(),
            filter: None,
            summary: String::new(),
        })
    }

    fn handle(
        &self,
        event: retrowork_platform::ViewEvent,
        _: &mut retrowork_platform::CommandContext<'_>,
    ) -> Result<(), retrowork_platform::CommandError> {
        if let retrowork_platform::ViewEvent::RowSelect(row) = event {
            self.0.row.set(Some(row));
        }
        Ok(())
    }
}

impl Module for ContextPlugin {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.context", "Context", semver::Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        use retrowork_platform::{CommandDefinition, MenuContext};
        let selection = Rc::new(ContextSelection::default());
        cx.view(
            ViewId::literal("test.items"),
            "Items",
            ViewLocation::Left,
            -100,
            Rc::new(ContextTree(Rc::clone(&selection))),
        )?;
        cx.view(
            ViewId::literal("test.rows"),
            "Rows",
            ViewLocation::Bottom,
            -100,
            Rc::new(ContextList(Rc::clone(&selection))),
        )?;
        let (reported, checked) = (Rc::clone(&selection), Rc::clone(&selection));
        cx.register_command(
            CommandDefinition::new(CommandId::literal("test.which"), "Which", move |cx| {
                let node = reported.node.borrow().clone().unwrap_or_default();
                cx.shell
                    .output()
                    .append(format!("which {node}"), Tone::Normal);
                Ok(())
            })
            .available_when(move |_, _, _| match checked.node.borrow().as_deref() {
                Some("b") => Err("b is not allowed".into()),
                _ => Ok(()),
            }),
        )?;
        cx.command(CommandId::literal("test.row"), "Row", move |cx| {
            let row = selection.row.get().unwrap_or_default();
            cx.shell.output().append(format!("row {row}"), Tone::Normal);
            Ok(())
        })?;
        cx.context_menu_item(
            MenuContext::TreeNode(ViewId::literal("test.items")),
            "which",
            "Which",
            CommandId::literal("test.which"),
            None,
            0,
        )?;
        cx.context_menu_item(
            MenuContext::ListRow(ViewId::literal("test.rows")),
            "row",
            "Row",
            CommandId::literal("test.row"),
            None,
            0,
        )
    }
}

const ITEMS_MENU: &str = "context.tree.test.items";
const WHICH: &str = "context.tree.test.items.which";
const ROWS_MENU: &str = "context.list.test.rows";

/// Opens the menus of the test tree and list by pointer and keyboard,
/// checks that they act on the item under the pointer and that Escape runs
/// nothing.
fn use_context_menus(ui: &mut Ui<'_>) -> Outcome {
    ui.click("view.test.items.node.a")?;
    // The right-click selects `b`, whose command is unavailable.
    ui.right_click("view.test.items.node.b")?;
    ui.expect_selected("view.test.items.node.b", true)?;
    let item = ui.visible(WHICH)?;
    if item.disabled_reason.as_deref() != Some("b is not allowed") {
        return Err(format!("`{WHICH}` is not disabled for `b`: {item:?}"));
    }
    let reason = ui.visible(&format!("{WHICH}.reason"))?;
    assert_eq!(reason.label, "b is not allowed");
    let mark = ui.trace_mark()?;
    ui.press("escape")?;
    ui.expect_absent(ITEMS_MENU)?;
    ui.expect_trace(mark, &[("context_menu.closed", ITEMS_MENU)])?;
    ui.expect_no_trace(mark, "command.executed")?;

    // A right-click on `a` acts on `a`, not on the selected `b`.
    ui.right_click("view.test.items.node.a")?;
    let mark = ui.trace_mark()?;
    ui.click(WHICH)?;
    ui.expect_absent(ITEMS_MENU)?;
    ui.expect_trace(
        mark,
        &[("ui.activate", WHICH), ("command.executed", "test.which")],
    )?;
    ui.click("dock.bottom.tab.output")?;
    ui.expect_output_contains("which a")?;

    // The menu key opens the menu of the selected node; Enter runs the
    // highlighted item.
    let mark = ui.trace_mark()?;
    ui.press("menu")?;
    ui.expect_present(ITEMS_MENU)?;
    ui.press("down")?;
    ui.press("enter")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.menu"),
            ("ui.activate", WHICH),
            ("command.executed", "test.which"),
        ],
    )?;

    ui.click("dock.bottom.tab.test.rows")?;
    ui.right_click("view.test.rows.row.1")?;
    ui.expect_selected("view.test.rows.row.1", true)?;
    let mark = ui.trace_mark()?;
    ui.click("context.list.test.rows.row")?;
    ui.expect_trace(mark, &[("command.executed", "test.row")])?;
    ui.click("dock.bottom.tab.output")?;
    ui.expect_output_contains("row 1")?;
    // Shift+F10 opens the menu of the row clicked last, once it is shown.
    ui.click("dock.bottom.tab.test.rows")?;
    let mark = ui.trace_mark()?;
    ui.press("shift-f10")?;
    ui.expect_present(ROWS_MENU)?;
    ui.press("escape")?;
    ui.expect_absent(ROWS_MENU)?;
    ui.expect_trace(mark, &[("ui.activate", "key.shift-f10")])?;
    ui.expect_no_trace(mark, "command.executed")
}

fn context_window(cx: &mut TestAppContext) -> Headless {
    let platform = Platform::builder().module(ContextPlugin).build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    platform.shell().output().clear();
    Headless::launch(cx, platform)
}

#[gpui::test]
fn context_menus_act_on_the_item_under_the_pointer(cx: &mut TestAppContext) {
    let mut driver = context_window(cx);
    use_context_menus(&mut Ui::new(&mut driver)).unwrap();
    let inventory = driver.cx.read(|cx| driver.workbench.read(cx).inventory());
    for control in [
        WHICH,
        "context.list.test.rows.row",
        "key.menu",
        "key.shift-f10",
    ] {
        assert!(inventory.iter().any(|item| item == control), "{control}");
    }

    let mut driver = context_window(cx);
    let mut broken = Sabotage::new(&mut driver, Fault::DropPointer, Duration::from_millis(20));
    expect_failure(
        use_context_menus(&mut Ui::new(&mut broken)),
        "`view.test.items.node.b` selected = true",
    );
    // One row lower: the right-click on the last node lands below it.
    let mut driver = context_window(cx);
    let misaimed = Fault::MisaimPointer { dx: 0., dy: 20. };
    let mut broken = Sabotage::new(&mut driver, misaimed, Duration::from_millis(20));
    expect_failure(
        use_context_menus(&mut Ui::new(&mut broken)),
        "`context.tree.test.items.which` to be visible",
    );
    let mut driver = context_window(cx);
    let mut broken = Sabotage::new(&mut driver, Fault::DropKeyboard, Duration::from_millis(20));
    expect_failure(
        use_context_menus(&mut Ui::new(&mut broken)),
        "`context.tree.test.items` to be absent",
    );
}

#[gpui::test]
fn debug_breakpoint_controls_follow_editor_input(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("debug-rust");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects/debug-rust");
    retrowork_testkit::e2e::copy_dir(&fixture, &project).unwrap();
    let state = directory.path().join("state");
    StateStore::new(state.join("state.json"))
        .save(&serde_json::json!({
            "schema": retrowork_platform::state::STATE_SCHEMA_VERSION,
            "active_views": { "left": "projects.tree" },
            "modules": { "retrowork.projects": {
                "open": [{ "root": project }],
                "active": project,
            }},
        }))
        .unwrap();
    let packages = sample_packages();
    let mut driver = Headless::launch(cx, demo_platform(packages.path(), Some(&state)));
    let mut ui = Ui::new(&mut driver);
    scenarios::prepare_debug(&mut ui).unwrap();
    scenarios::toggle_debug_breakpoint(&mut ui).unwrap();
    ui.wait_for("idle debug controls are disabled", |snapshot| {
        snapshot
            .find("toolbar.rust.debug.continue")
            .is_some_and(|node| node.disabled_reason.is_some())
    })
    .unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text_contains("doc.gutter.14", "Unverified breakpoint")
        .unwrap();
}
