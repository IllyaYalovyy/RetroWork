//! Profiles through the platform's public API: what each keeps, the ones that
//! come with some work, and the ones the user makes, with buttons of their own.

use std::{cell::Cell, path::Path, rc::Rc, time::Duration};

use retrowork_platform::{
    ActivationContext, ActivationError, CommandDefinition, CommandId, FocusTarget, Module,
    ModuleManifest, Platform, ProfileSpec, Shell, TextModel, ViewContent, ViewId, ViewLocation,
    ViewProvider,
    buttons::{
        ButtonPlace, COMMAND_ADD_BUTTON, COMMAND_BUTTONS, COMMAND_DELETE_GROUP, COMMAND_NEW_GROUP,
        COMMAND_REMOVE_BUTTON, COMMAND_RENAME_GROUP,
    },
    core::{COMMAND_MOVE_PANEL, COMMAND_RESET_LAYOUT, COMMAND_TOGGLE_LEFT_DOCK},
    profiles::{
        COMMAND_DELETE_PROFILE, COMMAND_NEW_PROFILE, COMMAND_PROFILE, COMMAND_RENAME_PROFILE,
    },
};
use serde_json::{Value, json};

struct Blank;
impl ViewProvider for Blank {
    fn content(&self, _: &Shell) -> ViewContent {
        ViewContent::Text(TextModel::default())
    }
}

/// Views and buttons for normal work, and a profile for a job that goes on
/// while its command is possible.
struct Work(Rc<Cell<bool>>);

impl Module for Work {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("work", "Work", semver::Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        for (id, location) in [
            ("work.files", ViewLocation::Left),
            ("work.notes", ViewLocation::Left),
            ("work.values", ViewLocation::Bottom),
            ("work.console", ViewLocation::Bottom),
        ] {
            let view = ViewId::literal(id);
            cx.view(view.clone(), id, location, 10, Rc::new(Blank))?;
            if location == ViewLocation::Bottom {
                cx.view_on_demand(&view)?;
            }
        }
        let going_on = Rc::clone(&self.0);
        let stop = CommandId::literal("work.stop");
        cx.register_command(
            CommandDefinition::new(stop.clone(), "Stop", |_| Ok(())).available_when(
                move |_, _, _| going_on.get().then_some(()).ok_or_else(|| "idle".into()),
            ),
        )?;
        cx.toolbar_group("job", "Job", 0, false)?;
        cx.toolbar_buttons("job", 0, &[("work.stop", "Stop", "square")])?;
        cx.profile(
            ProfileSpec::new("job", "Job", 10)
                .view(ViewId::literal("work.values"), ViewLocation::Right)
                .view(ViewId::literal("work.console"), ViewLocation::Bottom)
                .buttons("job")
                .during(stop)
                .keep(ViewId::literal("work.console")),
        )
    }
}

fn start(folder: &Path, going_on: &Rc<Cell<bool>>) -> Platform {
    Platform::builder()
        .module(Work(Rc::clone(going_on)))
        .state_file(folder.join("state.json"))
        .user_settings(folder.join("settings.toml"))
        .build()
}

fn run(platform: &mut Platform, command: &'static str, args: Value) -> Result<(), String> {
    platform
        .execute(&CommandId::literal(command), Some(&args))
        .map_err(|error| error.to_string())
}

/// The profile in use, the tabs of the bottom and the right dock with the front
/// ones in brackets, and the groups of buttons.
fn seen(platform: &Platform) -> String {
    let shell = platform.shell();
    let tabs = |dock| {
        let tabs = shell.docked_views(dock).into_iter().map(|view| {
            let name = view.id.as_str().trim_start_matches("work.");
            let front = shell.is_view_shown(view.id.as_str());
            if front {
                format!("[{name}]")
            } else {
                name.to_owned()
            }
        });
        tabs.collect::<Vec<_>>().join(" ")
    };
    let buttons: Vec<_> = (platform.toolbar().into_iter())
        .filter_map(|(group, _)| Some(group?.title.to_lowercase()))
        .collect();
    format!(
        "{}: {} | {} | {}",
        shell.profile(),
        tabs(ViewLocation::Bottom),
        tabs(ViewLocation::Right),
        buttons.join(" ")
    )
}

/// Closes the window, which waits until its state and settings are written.
fn stop(platform: Platform) {
    let shutdown = platform.begin_shutdown().unwrap();
    shutdown.shutdown(Duration::from_secs(5)).unwrap();
}

#[test]
fn a_profile_comes_with_its_work_and_gives_way_when_that_ends() {
    let folder = tempfile::tempdir().unwrap();
    let going_on = Rc::new(Cell::new(false));
    let mut platform = start(folder.path(), &going_on);
    platform.set_dock_size(ViewLocation::Bottom, 222.);
    platform.activate_view(&ViewId::literal("work.notes"));
    assert_eq!(seen(&platform), "editing: [output] |  | ");

    going_on.set(true);
    platform.caret_rested();
    assert_eq!(seen(&platform), "job: output [console] | [values] | job");
    // The other docks look as before, and what is moved now belongs to the job.
    assert_eq!(platform.shell().layout().bottom.size, 222.);
    assert!(platform.shell().is_view_shown("work.notes"));
    let console = ViewId::literal("work.console");
    platform.move_view(&console, ViewLocation::Right, None);
    assert_eq!(seen(&platform), "job: [output] | values [console] | job");

    // The work ends with the application, so it starts without the profile.
    stop(platform);
    going_on.set(false);
    let mut platform = start(folder.path(), &going_on);
    assert_eq!(seen(&platform), "editing: [output] |  | ");

    going_on.set(true);
    platform.caret_rested();
    assert_eq!(seen(&platform), "job: [output] | values [console] | job");
    going_on.set(false);
    platform.caret_rested();
    // What was in front when the work ended still is.
    assert_eq!(seen(&platform), "editing: output [console] |  | ");

    // A profile that the user chose meanwhile stays.
    going_on.set(true);
    platform.caret_rested();
    run(
        &mut platform,
        COMMAND_PROFILE,
        json!({"profile": "editing"}),
    )
    .unwrap();
    going_on.set(false);
    platform.caret_rested();
    assert_eq!(platform.shell().profile(), "editing");
    run(&mut platform, COMMAND_PROFILE, json!({"profile": "job"})).unwrap();
    for goes_on in [true, false] {
        going_on.set(goes_on);
        platform.caret_rested();
    }
    assert_eq!(platform.shell().profile(), "job");
    run(&mut platform, COMMAND_RESET_LAYOUT, json!({})).unwrap();
    assert_eq!(seen(&platform), "job: output [console] | [values] | job");
}

#[test]
fn the_user_makes_renames_and_deletes_profiles() {
    let folder = tempfile::tempdir().unwrap();
    let going_on = Rc::new(Cell::new(false));
    let mut platform = start(folder.path(), &going_on);
    let named = |name: &str| json!({ "name": name });
    platform.activate_view(&ViewId::literal("work.values"));
    run(&mut platform, COMMAND_BUTTONS, json!({"group": "job"})).unwrap();
    run(&mut platform, COMMAND_NEW_PROFILE, named(" Database ")).unwrap();
    let made = "Database: output [values] |  | job";
    assert_eq!(seen(&platform), made);
    for (name, reason) in [
        ("job", "There is a profile job already"),
        ("DATABASE", "There is a profile DATABASE already"),
        (" ", "Enter a name of at most 40 characters"),
    ] {
        let error = run(&mut platform, COMMAND_NEW_PROFILE, named(name)).unwrap_err();
        assert!(error.contains(reason), "{error}");
    }

    // It keeps later changes, also over a restart, and leaves the others alone.
    run(&mut platform, COMMAND_MOVE_PANEL, json!({"to": "right"})).unwrap();
    let changed = "Database: [output] | [values] | job";
    assert_eq!(seen(&platform), changed);
    run(&mut platform, COMMAND_RENAME_PROFILE, named("Data")).unwrap();
    stop(platform);
    let mut platform = start(folder.path(), &going_on);
    assert_eq!(seen(&platform), changed.replace("Database", "Data"));
    run(&mut platform, COMMAND_RESET_LAYOUT, json!({})).unwrap();
    assert_eq!(seen(&platform), made.replace("Database", "Data"));

    let choices = (platform.command_choices(&CommandId::literal(COMMAND_PROFILE))).unwrap();
    let offered: Vec<_> = (choices.iter())
        .map(|choice| (choice.label.as_str(), choice.selected))
        .collect();
    assert_eq!(
        offered,
        [("Editing", false), ("Job", false), ("Data", true)]
    );

    platform
        .execute(&CommandId::literal(COMMAND_DELETE_PROFILE), None)
        .unwrap();
    assert_eq!(platform.shell().profile(), "editing");
    let delete = CommandId::literal(COMMAND_DELETE_PROFILE);
    assert_eq!(
        platform.command_disabled_reason(&delete, None).as_deref(),
        Some("Editing is a built-in profile")
    );
}

/// The title, the icon and the position of each button in the last group of the
/// toolbar.
fn buttons(platform: &Platform) -> Vec<String> {
    let (_, items) = platform.toolbar().pop().unwrap();
    let button = |item: retrowork_platform::ToolbarItem| {
        format!(
            "{} {:?} {}",
            item.title,
            item.icon.unwrap_or_default(),
            item.order
        )
    };
    items.into_iter().map(button).collect()
}

#[test]
fn the_user_makes_groups_of_buttons_for_a_profile() {
    let folder = tempfile::tempdir().unwrap();
    let going_on = Rc::new(Cell::new(false));
    let mut platform = start(folder.path(), &going_on);
    // The first use of a profile takes over what Editing shows.
    let profile = |name: &str| json!({ "profile": name });
    for name in ["job", "editing"] {
        run(&mut platform, COMMAND_PROFILE, profile(name)).unwrap();
    }

    // A new group asks for its first button. It takes the icon that another
    // button for the same command has.
    run(&mut platform, COMMAND_NEW_GROUP, json!({"name": "Mine"})).unwrap();
    assert_eq!(seen(&platform), "editing: [output] |  | mine");
    let group = json!({ "group": "own.1" });
    assert_eq!(
        platform.shell_mut().take_focus_request(),
        Some(FocusTarget::CommandFor(
            CommandId::literal(COMMAND_ADD_BUTTON),
            group.clone()
        ))
    );
    for (command, title) in [
        ("work.stop", "Stop"),
        ("gone.command", "Gone"),
        (COMMAND_TOGGLE_LEFT_DOCK, "Left Dock"),
    ] {
        let button = json!({ "command": command, "title": title });
        run(&mut platform, COMMAND_ADD_BUTTON, button.clone()).unwrap();
        let again = run(&mut platform, COMMAND_ADD_BUTTON, button).unwrap_err();
        assert!(again.contains("Mine has a button"), "{again}");
    }
    // The module of one is missing, which keeps its place.
    assert_eq!(
        buttons(&platform),
        ["Stop \"square\" 0", "Left Dock \"\" 2"]
    );
    let place = |button| ButtonPlace {
        group: "own.1".to_owned(),
        button,
    };
    platform.move_button(&place(2), &place(0));
    assert_eq!(
        buttons(&platform),
        ["Left Dock \"\" 0", "Stop \"square\" 1"]
    );

    // Other profiles show the group when the user asks for it there.
    run(&mut platform, COMMAND_PROFILE, profile("job")).unwrap();
    assert!(seen(&platform).ends_with("| job"));
    let first = json!({ "command": "work.stop", "title": "Stop" });
    run(&mut platform, COMMAND_ADD_BUTTON, first).unwrap();
    assert!(seen(&platform).ends_with("| job job buttons"));
    run(&mut platform, COMMAND_BUTTONS, group.clone()).unwrap();
    assert!(seen(&platform).ends_with("| job mine job buttons"));

    // A renamed group stays where it is, also after a restart.
    let renamed = json!({ "group": "own.1", "name": "Tools" });
    run(&mut platform, COMMAND_RENAME_GROUP, renamed).unwrap();
    stop(platform);
    let mut platform = start(folder.path(), &going_on);
    assert!(seen(&platform).ends_with("| job tools job buttons"));
    let button = json!({ "group": "own.1", "button": 1 });
    run(&mut platform, COMMAND_REMOVE_BUTTON, button).unwrap();
    run(&mut platform, COMMAND_PROFILE, profile("editing")).unwrap();
    assert_eq!(buttons(&platform), ["Left Dock \"\" 0"]);
    run(&mut platform, COMMAND_DELETE_GROUP, group.clone()).unwrap();
    assert_eq!(seen(&platform), "editing: [output] |  | ");
    let delete = CommandId::literal(COMMAND_DELETE_GROUP);
    assert_eq!(
        platform
            .command_disabled_reason(&delete, Some(&group))
            .as_deref(),
        Some("This is not a group of your own")
    );
}
