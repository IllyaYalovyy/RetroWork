//! Dock layout through the platform's public API: commands, resizing,
//! revealing a hidden dock, and what survives a restart.

use std::{fs, rc::Rc, time::Duration};

use retrowork_platform::{
    CommandId, DockLayout, Module, ModuleManifest, Platform, Shell, StateStore, TextModel,
    ViewContent, ViewId, ViewLocation, ViewProvider,
    core::{
        COMMAND_RESET_LAYOUT, COMMAND_SHOW_OUTPUT, COMMAND_TOGGLE_BOTTOM_DOCK,
        COMMAND_TOGGLE_LEFT_DOCK, MENU_VIEW,
    },
};
use serde_json::{Value, json};

struct Blank;
impl ViewProvider for Blank {
    fn content(&self, _: &Shell) -> ViewContent {
        ViewContent::Text(TextModel::default())
    }
}

struct Views;
impl Module for Views {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("views", "Views", semver::Version::new(1, 0, 0))
    }
    fn activate(
        &self,
        cx: &mut retrowork_platform::ActivationContext<'_>,
    ) -> Result<(), retrowork_platform::ActivationError> {
        for (id, location) in [
            ("views.one", ViewLocation::Left),
            ("views.two", ViewLocation::Left),
            ("views.extra", ViewLocation::Bottom),
        ] {
            cx.view(ViewId::literal(id), id, location, 10, Rc::new(Blank))?;
        }
        Ok(())
    }
}

fn platform(path: &std::path::Path) -> Platform {
    Platform::builder()
        .module(Views)
        .state_store(StateStore::new(path))
        .build()
}

fn run(platform: &mut Platform, command: &'static str) {
    platform
        .execute(&CommandId::literal(command), None)
        .unwrap();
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
fn view_menu_and_shortcuts_reach_every_layout_command() {
    let platform = Platform::builder().module(Views).build();
    let contributions = platform.contributions();
    let view_menu = retrowork_platform::MenuId::literal(MENU_VIEW);
    let items: Vec<_> = contributions
        .menu_items(&view_menu)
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
    let before = *platform.shell().layout();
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
