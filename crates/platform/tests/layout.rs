//! Dock layout through the platform's public API: commands, resizing, moving
//! views, revealing a hidden dock, and what survives a restart.

use std::{fs, rc::Rc, time::Duration};

use retrowork_platform::{
    ActivationContext, ActivationError, CommandId, DockLayout, Module, ModuleManifest, Platform,
    Shell, TextModel, ViewContent, ViewId, ViewLocation, ViewProvider,
    core::{
        COMMAND_CLOSE_PANEL, COMMAND_MOVE_PANEL, COMMAND_OUTPUT_SOURCE, COMMAND_RESET_LAYOUT,
        COMMAND_SHOW_ON_RIGHT, COMMAND_SHOW_OUTPUT, COMMAND_SHOW_PANEL, COMMAND_TOGGLE_BOTTOM_DOCK,
        COMMAND_TOGGLE_LEFT_DOCK, COMMAND_TOGGLE_RIGHT_DOCK, MENU_WINDOW, VIEW_MESSAGES,
    },
};
use serde_json::{Value, json};

struct Blank;
impl ViewProvider for Blank {
    fn content(&self, _: &Shell) -> ViewContent {
        ViewContent::Text(TextModel::default())
    }
}

/// A view that is empty until the user asks for something.
struct OnDemand;
impl Module for OnDemand {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("on-demand", "On Demand", semver::Version::new(1, 0, 0))
    }
    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let view = ViewId::literal("views.answers");
        cx.view(
            view.clone(),
            "Answers",
            ViewLocation::Bottom,
            20,
            Rc::new(Blank),
        )?;
        cx.view_on_demand(&view)?;
        let beside = ViewId::literal("views.beside");
        cx.view(
            beside.clone(),
            "Beside",
            ViewLocation::Right,
            10,
            Rc::new(Blank),
        )?;
        cx.view_on_demand(&beside)
    }
}

struct Views;
impl Module for Views {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("views", "Views", semver::Version::new(1, 0, 0))
    }
    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        for (id, location) in [
            ("views.one", ViewLocation::Left),
            ("views.two", ViewLocation::Left),
            ("views.lower", ViewLocation::LeftLower),
            ("views.extra", ViewLocation::Bottom),
            ("views.last", ViewLocation::Bottom),
        ] {
            cx.view(ViewId::literal(id), id, location, 10, Rc::new(Blank))?;
        }
        Ok(())
    }
}

fn platform(path: &std::path::Path) -> Platform {
    Platform::builder().module(Views).state_file(path).build()
}

fn run(platform: &mut Platform, command: &'static str) {
    platform
        .execute(&CommandId::literal(command), None)
        .unwrap();
}

/// The tabs at `location`, with the front one in brackets.
fn tabs(platform: &Platform, location: ViewLocation) -> String {
    let shell = platform.shell();
    let front = shell.active_view(location);
    let names = shell.docked_views(location).into_iter().map(|view| {
        let name = view.id.as_str().trim_start_matches("views.");
        if Some(&view.id) == front {
            format!("[{name}]")
        } else {
            name.to_owned()
        }
    });
    names.collect::<Vec<_>>().join(" ")
}

/// Picks `choice` of Show on the Right, as the menu and the command palette do.
fn pick_right(platform: &mut Platform, choice: &str) {
    let command = CommandId::literal(COMMAND_SHOW_ON_RIGHT);
    let choices = platform.command_choices(&command).unwrap();
    let picked = (choices.iter().find(|offered| offered.id == choice))
        .unwrap_or_else(|| panic!("no choice `{choice}` in {choices:?}"));
    platform.execute(&command, Some(&picked.args)).unwrap();
}

fn flush(platform: &Platform) {
    platform
        .persistence()
        .unwrap()
        .flush(Duration::from_secs(5))
        .unwrap();
}

fn output(platform: &Platform) -> Vec<String> {
    (platform.shell().output().lines().iter())
        .map(|line| line.text.clone())
        .collect()
}

#[test]
fn commands_show_hide_and_reset_the_docks() {
    let mut platform = Platform::builder().module(Views).build();
    assert_eq!(*platform.shell().layout(), DockLayout::default());

    run(&mut platform, COMMAND_TOGGLE_LEFT_DOCK);
    assert!(!platform.shell().layout().left.visible);
    assert!(platform.shell().layout().bottom.visible);
    assert_eq!(platform.shell().status(), "Left Dock hidden");
    run(&mut platform, COMMAND_TOGGLE_BOTTOM_DOCK);
    assert!(!platform.shell().layout().bottom.visible);
    run(&mut platform, COMMAND_TOGGLE_LEFT_DOCK);
    assert!(platform.shell().layout().left.visible);
    assert_eq!(platform.shell().status(), "Left Dock shown");

    platform.set_dock_size(ViewLocation::Left, 333.);
    run(&mut platform, COMMAND_RESET_LAYOUT);
    assert_eq!(*platform.shell().layout(), DockLayout::default());
    assert_eq!(platform.shell().status(), "Layout reset");

    let trace = platform.shell().trace().since(0);
    let changes = trace.iter().filter(|event| event.kind == "layout.changed");
    assert_eq!(changes.count(), 5, "reset to the default is a change too");
}

#[test]
fn reset_restores_the_layout_and_tabs_of_a_fresh_launch() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.json");
    let docks = |platform: &Platform| {
        let tabs = ViewLocation::DOCKS.map(|location| tabs(platform, location));
        (platform.shell().layout().clone(), tabs)
    };
    let fresh = docks(&Platform::builder().module(Views).build());
    let front = ["[one] two", "[lower]", "[output] extra last", ""];
    assert_eq!(fresh, (DockLayout::default(), front.map(str::to_owned)));

    let mut platform = platform(&path);
    let choose_other_tabs = |platform: &mut Platform| {
        assert!(platform.activate_view(&ViewId::literal("views.two")));
        assert!(platform.activate_view(&ViewId::literal("views.last")));
    };
    // Only the tabs differ. Hiding a dock and showing it again keeps its tab.
    choose_other_tabs(&mut platform);
    run(&mut platform, COMMAND_TOGGLE_BOTTOM_DOCK);
    run(&mut platform, COMMAND_TOGGLE_BOTTOM_DOCK);
    assert_eq!(*platform.shell().layout(), DockLayout::default());
    assert_eq!(tabs(&platform, ViewLocation::Left), "one [two]");
    assert_eq!(tabs(&platform, ViewLocation::Bottom), "output extra [last]");
    run(&mut platform, COMMAND_RESET_LAYOUT);
    assert_eq!(docks(&platform), fresh);

    // The right dock holds the first bottom view, or the one in front.
    for view in ["output", "views.last"] {
        choose_other_tabs(&mut platform);
        pick_right(&mut platform, view);
        assert_ne!(tabs(&platform, ViewLocation::Right), "");
        run(&mut platform, COMMAND_RESET_LAYOUT);
        assert_eq!(docks(&platform), fresh);
    }

    // The next session starts from what the reset left.
    flush(&platform);
    drop(platform);
    assert_eq!(docks(&self::platform(&path)), fresh);
}

#[test]
fn window_menu_and_shortcuts_reach_every_layout_command() {
    let platform = Platform::builder().module(Views).build();
    let contributions = platform.contributions();
    let window_menu = retrowork_platform::MenuId::literal(MENU_WINDOW);
    let items: Vec<_> = contributions
        .menu_items(&window_menu)
        .into_iter()
        .map(|item| item.command.as_str().to_owned())
        .collect();
    let chords: Vec<_> = contributions
        .key_bindings()
        .iter()
        .map(|binding| {
            (
                binding.chord.as_str().to_owned(),
                binding.command.as_str().to_owned(),
            )
        })
        .collect();
    for (command, chord) in [
        (COMMAND_TOGGLE_LEFT_DOCK, "ctrl-b"),
        (COMMAND_TOGGLE_BOTTOM_DOCK, "ctrl-j"),
        (COMMAND_TOGGLE_RIGHT_DOCK, "ctrl-shift-b"),
        (COMMAND_RESET_LAYOUT, "ctrl-0"),
    ] {
        assert!(
            items.contains(&command.to_owned()),
            "{command} has no menu item"
        );
        assert!(chords.contains(&(chord.to_owned(), command.to_owned())));
    }
}

#[test]
fn a_resize_is_kept_within_the_limits_and_ignored_at_shutdown() {
    let mut platform = Platform::builder().module(Views).build();
    platform.set_dock_size(ViewLocation::Bottom, 5.);
    assert_eq!(platform.shell().layout().bottom.size, 70.);
    platform.set_dock_size(ViewLocation::Left, 100_000.);
    assert_eq!(platform.shell().layout().left.size, 640.);
    platform.set_dock_size(ViewLocation::Dialog, 100.);
    let before = platform.shell().layout().clone();
    platform.begin_shutdown();
    platform.set_dock_size(ViewLocation::Left, 200.);
    assert_eq!(*platform.shell().layout(), before);
}

#[test]
fn showing_a_view_reveals_its_hidden_dock() {
    let mut platform = Platform::builder().module(Views).build();
    run(&mut platform, COMMAND_TOGGLE_BOTTOM_DOCK);
    run(&mut platform, COMMAND_SHOW_OUTPUT);
    assert!(platform.shell().layout().bottom.visible);

    run(&mut platform, COMMAND_TOGGLE_LEFT_DOCK);
    assert!(platform.activate_view(&ViewId::literal("views.two")));
    assert!(platform.shell().layout().left.visible);
}

#[test]
fn sizes_visibility_and_active_views_survive_a_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.json");
    {
        let mut platform = platform(&path);
        assert!(platform.activate_view(&ViewId::literal("views.two")));
        assert!(platform.activate_view(&ViewId::literal("views.extra")));
        platform.set_dock_size(ViewLocation::Left, 301.);
        platform.set_dock_size(ViewLocation::Bottom, 123.);
        run(&mut platform, COMMAND_TOGGLE_BOTTOM_DOCK);
        flush(&platform);
    }
    let platform = platform(&path);
    let layout = platform.shell().layout();
    assert_eq!((layout.left.size, layout.left.visible), (301., true));
    assert_eq!((layout.bottom.size, layout.bottom.visible), (123., false));
    let active = |location| platform.shell().active_view(location).unwrap().to_string();
    assert_eq!(active(ViewLocation::Left), "views.two");
    assert_eq!(active(ViewLocation::Bottom), "views.extra");
    assert!(
        output(&platform).is_empty(),
        "a good layout is not remarked on"
    );
}

#[test]
fn a_layout_that_cannot_be_used_gives_the_default_and_a_message() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.json");
    {
        let mut platform = platform(&path);
        platform.set_dock_size(ViewLocation::Left, 301.);
        assert!(platform.activate_view(&ViewId::literal("views.two")));
        flush(&platform);
    }
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for (broken, reason) in [
        (json!({"version": 99}), "layout version 99"),
        (json!("garbage"), "no layout version"),
        (Value::Null, "no layout version"),
        (json!({"version": 1, "left": 1}), "not a dock layout"),
    ] {
        let mut changed = saved.clone();
        changed["layout"] = broken;
        fs::write(&path, serde_json::to_vec(&changed).unwrap()).unwrap();
        let platform = platform(&path);
        assert_eq!(*platform.shell().layout(), DockLayout::default());
        let messages = output(&platform);
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert!(
            messages[0].contains("saved dock layout was not used"),
            "{messages:?}"
        );
        assert!(messages[0].contains(reason), "{messages:?}");
        assert!(platform.shell().status().contains(reason));
        assert!(
            (platform.shell().trace().since(0).iter()).any(|event| event.kind == "layout.rejected")
        );
        assert_eq!(
            platform
                .shell()
                .active_view(ViewLocation::Left)
                .unwrap()
                .as_str(),
            "views.two",
            "the rest of the session is restored"
        );
    }
}

#[test]
fn a_session_saved_without_a_layout_restores_silently_with_the_default() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.json");
    {
        let mut platform = platform(&path);
        platform.set_dock_size(ViewLocation::Left, 301.);
        assert!(platform.activate_view(&ViewId::literal("views.two")));
        flush(&platform);
    }
    let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    saved.as_object_mut().unwrap().remove("layout");
    fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
    let platform = platform(&path);
    assert_eq!(*platform.shell().layout(), DockLayout::default());
    assert!(output(&platform).is_empty());
    assert_eq!(
        platform
            .shell()
            .active_view(ViewLocation::Left)
            .unwrap()
            .as_str(),
        "views.two"
    );
}

#[test]
fn views_of_the_bottom_dock_move_to_the_right_one_and_back() {
    let mut platform = Platform::builder().module(Views).build();
    let bottom = |platform: &Platform| tabs(platform, ViewLocation::Bottom);
    let right = |platform: &Platform| tabs(platform, ViewLocation::Right);
    let command = CommandId::literal(COMMAND_SHOW_ON_RIGHT);
    // Every choice, with a star at the views on the right.
    let offered = |platform: &Platform| {
        let choices = platform.command_choices(&command).unwrap();
        let names = choices.iter().map(|choice| {
            let mark = if choice.selected { "*" } else { "" };
            format!("{mark}{}", choice.id)
        });
        names.collect::<Vec<_>>().join(" ")
    };
    let toggle = CommandId::literal(COMMAND_TOGGLE_RIGHT_DOCK);
    let left = "views.one views.two views.lower";
    assert_eq!(
        offered(&platform),
        format!("{left} output views.extra views.last")
    );
    assert_eq!(right(&platform), "");
    assert_eq!(platform.command_checked(&toggle), Some(false));
    assert_eq!(
        platform.command_disabled_reason(&toggle, None).as_deref(),
        Some("The right dock is empty")
    );

    // The tab after the front one comes to the front when that leaves.
    assert!(platform.activate_view(&ViewId::literal("views.extra")));
    pick_right(&mut platform, "views.extra");
    assert_eq!(bottom(&platform), "output [last]");
    assert_eq!(right(&platform), "[extra]");
    assert!(platform.shell().is_view_shown("views.extra"));
    assert_eq!(
        offered(&platform),
        format!("{left} output *views.extra views.last")
    );
    assert_eq!(platform.command_checked(&toggle), Some(true));

    // The next one joins it, and stays there when its command shows it.
    pick_right(&mut platform, "output");
    assert_eq!(bottom(&platform), "[last]");
    assert_eq!(right(&platform), "extra [output]");
    run(&mut platform, COMMAND_TOGGLE_RIGHT_DOCK);
    assert!(!platform.shell().is_view_shown("output"));
    assert_eq!(
        offered(&platform),
        format!("{left} output views.extra views.last")
    );
    run(&mut platform, COMMAND_SHOW_OUTPUT);
    assert!(platform.shell().is_view_shown("output"));
    assert_eq!(right(&platform), "extra [output]");

    // Each returns to its own place, behind the front tab.
    pick_right(&mut platform, "output");
    assert_eq!(bottom(&platform), "output [last]");
    pick_right(&mut platform, "views.extra");
    assert_eq!(bottom(&platform), "output extra [last]");
    assert_eq!(right(&platform), "");

    for args in [json!({"view": "views.none"}), json!({})] {
        assert!(platform.execute(&command, Some(&args)).is_err(), "{args}");
    }
    assert!(platform.execute(&command, None).is_err());
    assert_eq!(right(&platform), "");
}

#[test]
fn a_view_made_for_the_right_opens_there_and_hides_the_dock_when_it_closes() {
    let mut platform = Platform::builder().module(Views).module(OnDemand).build();
    let beside = ViewId::literal("views.beside");
    let right = |platform: &Platform| tabs(platform, ViewLocation::Right);
    assert_eq!(right(&platform), "");
    show_panel(&mut platform, "views.beside");
    assert_eq!(right(&platform), "[beside]");
    assert_eq!(platform.shell().dock_of(&beside), Some(ViewLocation::Right));

    platform.close_view(&beside);
    assert!(!platform.shell().is_view_shown("views.beside"));
    pick_right(&mut platform, "views.beside");
    assert!(platform.shell().is_view_shown("views.beside"));
    // It has no other dock to go to.
    pick_right(&mut platform, "views.beside");
    assert_eq!(right(&platform), "");
}

#[test]
fn a_panel_moves_to_any_place_and_stays_there_after_a_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.json");
    let bottom = |platform: &Platform| tabs(platform, ViewLocation::Bottom);
    let id = ViewId::literal;
    let mut platform = self::platform(&path);

    // It takes the place of the tab it is put on, from either side.
    platform.move_view(
        &id("views.one"),
        ViewLocation::Bottom,
        Some(&id("views.extra")),
    );
    assert_eq!(bottom(&platform), "output [one] extra last");
    assert_eq!(tabs(&platform, ViewLocation::Left), "[two]");
    platform.move_view(
        &id("views.one"),
        ViewLocation::Bottom,
        Some(&id("views.last")),
    );
    assert_eq!(bottom(&platform), "output extra last [one]");
    platform.move_view(&id("views.one"), ViewLocation::Bottom, Some(&id("output")));
    assert_eq!(bottom(&platform), "[one] output extra last");

    // The commands act on the panel in front of the dock that was used last.
    assert!(platform.activate_view(&id("views.extra")));
    let command = CommandId::literal(COMMAND_MOVE_PANEL);
    let choices = platform.command_choices(&command).unwrap();
    let offered: Vec<_> = (choices.iter())
        .map(|choice| (choice.label.as_str(), choice.selected))
        .collect();
    assert_eq!(
        offered,
        [
            ("views.extra to the Left", false),
            ("views.extra to the Lower Left", false),
            ("views.extra to the Bottom", true),
            ("views.extra to the Right", false),
        ]
    );
    let to = |place: &str| json!({ "to": place });
    assert_eq!(
        (platform.command_disabled_reason(&command, Some(&to("bottom")))).as_deref(),
        Some("views.extra is there already")
    );
    platform.execute(&command, Some(&to("left-lower"))).unwrap();
    assert_eq!(
        platform.shell().status(),
        "views.extra moved to the lower left"
    );
    assert!(platform.execute(&command, Some(&to("dialog"))).is_err());

    let check = |platform: &Platform| {
        assert_eq!(tabs(platform, ViewLocation::LeftLower), "lower [extra]");
        assert_eq!(bottom(platform), "one output [last]");
        assert_eq!(tabs(platform, ViewLocation::Left), "[two]");
    };
    check(&platform);
    flush(&platform);
    drop(platform);
    let mut platform = self::platform(&path);
    check(&platform);

    assert!(platform.activate_view(&id("views.one")));
    run(&mut platform, COMMAND_CLOSE_PANEL);
    assert_eq!(bottom(&platform), "[output] last");
    run(&mut platform, COMMAND_RESET_LAYOUT);
    assert_eq!(*platform.shell().layout(), DockLayout::default());
    assert_eq!(bottom(&platform), "[output] extra last");
}

/// Picks `view` in Window > Panel.
fn show_panel(platform: &mut Platform, view: &str) {
    let args = json!({"view": view});
    platform
        .execute(&CommandId::literal(COMMAND_SHOW_PANEL), Some(&args))
        .unwrap();
}

#[test]
fn a_view_on_demand_has_a_tab_from_when_it_is_shown_until_it_is_closed() {
    let folder = tempfile::tempdir().unwrap();
    let start = || {
        Platform::builder()
            .module(Views)
            .module(OnDemand)
            .state_file(folder.path().join("state.json"))
            .build()
    };
    let bottom = |platform: &Platform| tabs(platform, ViewLocation::Bottom);
    let mut platform = start();
    assert_eq!(bottom(&platform), "[output] extra last");
    let command = CommandId::literal(COMMAND_SHOW_PANEL);
    let choices = platform.command_choices(&command).unwrap();
    let selected = |id: &str| {
        choices
            .iter()
            .any(|choice| choice.id == id && choice.selected)
    };
    assert!(selected("views.extra") && !selected("views.answers"));

    show_panel(&mut platform, "views.answers");
    assert_eq!(bottom(&platform), "output extra last [answers]");
    show_panel(&mut platform, "views.extra");
    flush(&platform);
    drop(platform);

    let mut platform = start();
    assert_eq!(bottom(&platform), "output [extra] last answers");
    platform.close_view(&ViewId::literal("views.answers"));
    assert_eq!(bottom(&platform), "output [extra] last");
    pick_right(&mut platform, "views.answers");
    assert_eq!(tabs(&platform, ViewLocation::Right), "[answers]");
    platform.close_view(&ViewId::literal("views.answers"));
    assert!(!platform.shell().layout().right.visible);
    assert_eq!(bottom(&platform), "output [extra] last");
    run(&mut platform, COMMAND_RESET_LAYOUT);
    assert_eq!(tabs(&platform, ViewLocation::Right), "");
    assert_eq!(bottom(&platform), "[output] extra last");
}

#[test]
fn closing_a_tab_shows_the_next_one_and_the_last_hides_the_dock() {
    let mut platform = Platform::builder().module(Views).build();
    let close = |platform: &mut Platform, view: &str| {
        platform.close_view(&ViewId::new(view).unwrap());
        tabs(platform, ViewLocation::Bottom)
    };
    show_panel(&mut platform, "views.extra");
    assert_eq!(close(&mut platform, "output"), "[extra] last");
    assert_eq!(close(&mut platform, "views.extra"), "[last]");
    assert!(platform.shell().layout().bottom.visible);
    assert_eq!(close(&mut platform, "views.last"), "[last]");
    assert!(!platform.shell().layout().bottom.visible);

    run(&mut platform, COMMAND_SHOW_OUTPUT);
    assert_eq!(tabs(&platform, ViewLocation::Bottom), "[output] last");
    assert!(platform.shell().layout().bottom.visible);
}

#[test]
fn showing_the_lower_left_pane_shows_its_dock() {
    let mut platform = Platform::builder().module(Views).build();
    let lower = ViewId::literal("views.lower");
    platform
        .shell_mut()
        .set_dock_visible(ViewLocation::LeftLower, false);
    assert!(platform.shell().is_view_shown("views.one"));
    assert!(!platform.shell().is_view_shown("views.lower"));
    run(&mut platform, COMMAND_TOGGLE_LEFT_DOCK);
    assert!(platform.activate_view(&lower));
    assert!(platform.shell().is_view_shown("views.lower"));
    assert!(platform.shell().is_view_shown("views.one"));
}

#[test]
fn a_view_on_the_right_survives_a_restart_even_without_its_module() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.json");
    let two = ViewId::literal("views.two");
    {
        let mut platform = platform(&path);
        pick_right(&mut platform, "views.extra");
        assert!(platform.activate_view(&two));
        platform.set_dock_size(ViewLocation::Right, 345.);
        platform.set_dock_size(ViewLocation::LeftLower, 155.);
        platform
            .shell_mut()
            .set_dock_visible(ViewLocation::LeftLower, false);
        flush(&platform);
    }
    let check = |platform: &Platform| {
        assert_eq!(tabs(platform, ViewLocation::Bottom), "[output] last");
        assert_eq!(tabs(platform, ViewLocation::Right), "[extra]");
        let layout = platform.shell().layout();
        assert_eq!((layout.right.size, layout.left_lower.size), (345., 155.));
        assert!(layout.left.visible && !layout.left_lower.visible);
    };
    let restored = platform(&path);
    check(&restored);
    assert_eq!(tabs(&restored, ViewLocation::Left), "one [two]");
    drop(restored);
    {
        // A session without the module that owns the view leaves the right empty.
        let mut bare = Platform::builder().state_file(&path).build();
        assert_eq!(tabs(&bare, ViewLocation::Right), "");
        bare.set_dock_size(ViewLocation::Bottom, 200.);
        flush(&bare);
    }
    check(&platform(&path));
}

#[test]
fn a_session_saved_with_two_docks_opens_with_the_lower_pane_and_an_empty_right() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.json");
    // `views.lower` was a tab of the left dock when this was saved.
    let saved = json!({
        "schema": 1,
        "active_views": {"left": "views.lower", "bottom": "views.extra"},
        "layout": {
            "version": 1,
            "left": {"size": 301.0, "visible": true},
            "bottom": {"size": 123.0, "visible": false},
        },
    });
    fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
    let platform = platform(&path);
    assert_eq!(tabs(&platform, ViewLocation::Left), "[one] two");
    assert_eq!(tabs(&platform, ViewLocation::LeftLower), "[lower]");
    assert_eq!(tabs(&platform, ViewLocation::Right), "");
    assert_eq!(tabs(&platform, ViewLocation::Bottom), "output [extra] last");
    let layout = platform.shell().layout();
    assert_eq!((layout.left.size, layout.left.visible), (301., true));
    assert_eq!((layout.bottom.size, layout.bottom.visible), (123., false));
    assert!(output(&platform).is_empty());
}

/// Two sources of the Output pane, the second of which fails when it is asked.
struct Sources;
impl Module for Sources {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("sources", "Sources", semver::Version::new(1, 0, 0))
    }
    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let place = ViewLocation::Output;
        cx.view(ViewId::literal(TOOL), "Tool", place, 10, Rc::new(Blank))
    }
}

struct FailingSource;
impl ViewProvider for FailingSource {
    fn content(&self, _: &Shell) -> ViewContent {
        panic!("no text")
    }
}
impl Module for FailingSource {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("failing", "Failing", semver::Version::new(1, 0, 0))
    }
    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let (view, place) = (ViewId::literal(FAILING), ViewLocation::Output);
        cx.view(view, "Failing", place, 20, Rc::new(FailingSource))
    }
}

const TOOL: &str = "sources.tool";
const FAILING: &str = "failing.log";

fn with_sources(path: &std::path::Path) -> Platform {
    Platform::builder()
        .module(Views)
        .module(Sources)
        .module(FailingSource)
        .state_file(path)
        .build()
}

#[test]
fn output_shows_one_of_its_sources_and_keeps_it_over_a_restart() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("state.json");
    let mut platform = with_sources(&path);
    let command = CommandId::literal(COMMAND_OUTPUT_SOURCE);
    let sources = |platform: &Platform| {
        let choices = platform.command_choices(&command).unwrap().into_iter();
        choices
            .map(|choice| (choice.label, choice.selected))
            .collect::<Vec<_>>()
    };
    let named = |chosen: &str| {
        ["Messages", "Tool", "Failing"].map(|name| (name.to_owned(), name == chosen))
    };
    assert_eq!(sources(&platform), named("Messages"));
    assert!(platform.shell().is_view_shown(VIEW_MESSAGES));

    // Showing a source shows the pane, wherever that is. The sources have no tabs.
    pick_right(&mut platform, "output");
    show_panel(&mut platform, "views.extra");
    run(&mut platform, COMMAND_TOGGLE_RIGHT_DOCK);
    assert!(!platform.shell().is_view_shown(VIEW_MESSAGES));
    platform
        .execute(&command, Some(&json!({ "view": TOOL })))
        .unwrap();
    assert_eq!(tabs(&platform, ViewLocation::Right), "[output]");
    assert_eq!(tabs(&platform, ViewLocation::Bottom), "[extra] last");
    assert!(platform.shell().is_view_shown(TOOL));
    assert!(!platform.shell().is_view_shown(VIEW_MESSAGES));

    // A failure is shown too, but not in the place of a pane in which the user types, where
    // the source is only chosen. Nor does it take away a search field in a source. Another
    // pane gives way, and the one shown gets its keyboard.
    let fail = |platform: &mut Platform, view, keyboard, takes_text| {
        let shell = platform.shell_mut();
        shell.set_keyboard(Some(keyboard), takes_text);
        shell.show_failure(&ViewId::literal(view));
        platform.flush_requests().unwrap();
        platform.shell_mut().take_pane_to_enter()
    };
    let right = ViewLocation::Right;
    run(&mut platform, COMMAND_TOGGLE_RIGHT_DOCK);
    let bottom = ViewLocation::Bottom;
    assert_eq!(fail(&mut platform, VIEW_MESSAGES, bottom, true), None);
    assert!(platform.shell().is_view_shown(VIEW_MESSAGES));
    assert_eq!(fail(&mut platform, TOOL, right, true), None);
    assert!(platform.shell().is_view_shown(VIEW_MESSAGES));
    pick_right(&mut platform, "views.extra");
    let entered = fail(&mut platform, VIEW_MESSAGES, right, false);
    assert_eq!(entered, Some(ViewId::literal("output")));
    assert!(platform.shell().is_view_shown(VIEW_MESSAGES));
    show_panel(&mut platform, "views.extra");
    assert_eq!(fail(&mut platform, TOOL, right, true), None);
    assert_eq!(tabs(&platform, right), "output [extra]");
    assert_eq!(sources(&platform), named("Tool"));
    flush(&platform);
    drop(platform);

    let mut platform = with_sources(&path);
    assert_eq!(sources(&platform), named("Tool"));
    // The command of each source chooses it.
    run(&mut platform, COMMAND_SHOW_OUTPUT);
    assert_eq!(sources(&platform), named("Messages"));

    // A failed module costs only its own source.
    show_panel(&mut platform, FAILING);
    let content = |platform: &Platform, view: &str| {
        let pane = platform.shell().view_in_pane(&ViewId::literal("output"));
        assert_eq!(pane.as_str(), view);
        platform.view_content(&pane).unwrap()
    };
    let failed = content(&platform, FAILING);
    assert!(matches!(failed, ViewContent::Failed(_)), "{failed:?}");
    show_panel(&mut platform, TOOL);
    assert!(matches!(content(&platform, TOOL), ViewContent::Text(_)));
}

#[test]
fn a_layout_from_when_each_source_was_a_pane_shows_the_source_in_output() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("state.json");
    let mut platform = with_sources(&path);
    platform.set_dock_size(ViewLocation::Bottom, 300.);
    flush(&platform);
    drop(platform);
    let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    saved["active_views"] = json!({ "bottom": TOOL, "left": "views.two" });
    saved["layout"]["tabs"] = json!({ TOOL: true, "output": false });
    saved["layout"]["order"] = json!({ "bottom": ["views.last", TOOL, "output"] });
    fs::write(&path, saved.to_string()).unwrap();

    let platform = with_sources(&path);
    assert_eq!(platform.shell().layout().bottom.size, 300.);
    assert_eq!(tabs(&platform, ViewLocation::Left), "one [two]");
    assert_eq!(tabs(&platform, ViewLocation::Bottom), "last [output] extra");
    assert!(platform.shell().is_view_shown(TOOL));
}
