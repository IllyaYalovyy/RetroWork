//! Forms: how what the user makes of a field reaches the view.

use super::*;
use retrowork_platform::{
    FieldInput, FieldValue, FormField, FormModel, FormSection, InputAction, TreeModel, TreeNode,
};
use std::{cell::RefCell, collections::BTreeSet};

/// The values of the test form.
struct Values {
    /// The row that the form is about.
    row: String,
    /// The name that each row has.
    names: [String; 2],
    secret: String,
    speed: usize,
    tags: [bool; 2],
    loud: bool,
    /// How often the button was pressed.
    saved: usize,
}

struct ValuesView(Rc<RefCell<Values>>);

impl ValuesView {
    const ID: &str = "test.form";
}

impl ViewProvider for ValuesView {
    fn content(&self, _: &Shell) -> ViewContent {
        let values = self.0.borrow();
        let [first, second] = &values.names;
        let name = if values.row == "first" { first } else { second };
        let secret = FieldValue::Text {
            text: values.secret.clone(),
            hint: String::new(),
            secret: true,
        };
        let speed = FieldValue::OneOf {
            options: vec!["slow".into(), "fast".into()],
            chosen: Some(values.speed),
            otherwise: String::new(),
        };
        let tags = FieldValue::AnyOf(vec![
            ("red".into(), values.tags[0]),
            ("blue".into(), values.tags[1]),
        ]);
        let fields = vec![
            FormField::new("name", "Name", FieldValue::text(name, "")),
            FormField::new("secret", "Secret", secret),
            FormField::new("speed", "Speed", speed),
            FormField::new("tags", "Tags", tags),
            FormField::new("loud", "Loud", FieldValue::Switch(values.loud)),
        ];
        let tree = TreeModel {
            roots: vec![
                TreeNode::leaf("first", first),
                TreeNode::leaf("second", second),
            ],
            selected: Some(values.row.clone()),
            ..TreeModel::default()
        };
        let form = FormModel {
            title: name.clone(),
            sections: vec![FormSection {
                title: None,
                fields,
            }],
            actions: vec![InputAction {
                id: "save",
                label: "Save".into(),
                enabled: true,
            }],
            ..FormModel::default()
        };
        ViewContent::TreeForm(tree, form)
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let mut values = self.0.borrow_mut();
        match event {
            ViewEvent::TreeSelect(row) => values.row = row,
            ViewEvent::InputAction { .. } => {
                values.saved += 1;
                cx.shell.request_field(ViewId::literal(Self::ID), "name");
            }
            ViewEvent::FieldChanged(field, input) => match (field.as_str(), input) {
                ("name", FieldInput::Text(name)) if name.is_empty() => {
                    return Err(CommandError::failed("a name is missing"));
                }
                ("name", FieldInput::Text(name)) => {
                    let row = usize::from(values.row == "second");
                    values.names[row] = name;
                }
                ("secret", FieldInput::Text(secret)) => values.secret = secret,
                ("speed", FieldInput::Option(speed)) => values.speed = speed,
                ("tags", FieldInput::Option(tag)) => values.tags[tag] ^= true,
                ("loud", FieldInput::Switch(loud)) => values.loud = loud,
                other => panic!("unexpected input: {other:?}"),
            },
            _ => {}
        }
        Ok(())
    }
}

/// Shows the test form in a dialog with Ctrl+Alt+Shift+Y.
struct FormPlugin(Rc<RefCell<Values>>);

impl Module for FormPlugin {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.form", "Form", semver::Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let view = ViewId::literal(ValuesView::ID);
        let provider = Rc::new(ValuesView(Rc::clone(&self.0)));
        cx.view(view.clone(), "Form", ViewLocation::Dialog, 0, provider)?;
        let command = CommandId::literal("test.show-form");
        cx.command(command.clone(), "Show Form", move |cx| {
            cx.shell.show_view(view.clone());
            Ok(())
        })?;
        cx.key_binding("ctrl-alt-shift-y", command, None)
    }
}

#[gpui::test]
fn a_form_sends_what_the_user_makes_of_its_fields(cx: &mut TestAppContext) {
    let values = Rc::new(RefCell::new(Values {
        row: "first".into(),
        names: ["One".into(), "Two".into()],
        secret: String::new(),
        speed: 0,
        tags: [false; 2],
        loud: false,
        saved: 0,
    }));
    let plugin = FormPlugin(Rc::clone(&values));
    let mut driver = Headless::launch(cx, Platform::builder().module(plugin).build());
    let mut ui = Ui::new(&mut driver);
    let field = |id: &str| format!("view.test.form.field.{id}");
    let (name, problem) = (field("name"), field("name.problem"));
    let (second, save) = ("view.test.form.node.second", "view.test.form.button.save");

    // The tree has the keyboard at first.
    ui.press("ctrl-alt-shift-y").unwrap();
    ui.press("down").unwrap();
    ui.expect_selected(second, true).unwrap();
    ui.press("up").unwrap();
    // A text counts when Enter is pressed.
    ui.click(&name).unwrap();
    ui.press("ctrl-a").unwrap();
    ui.type_text("Uno").unwrap();
    assert_eq!(values.borrow().names[0], "One");
    ui.press("enter").unwrap();
    ui.expect_text("view.test.form.form.title", "Uno").unwrap();
    // One that is refused stays, with the reason, and holds up the rest.
    ui.press("ctrl-a").unwrap();
    ui.press("backspace").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text(&problem, "a name is missing").unwrap();
    ui.click(save).unwrap();
    ui.click(second).unwrap();
    ui.expect_focused(&name).unwrap();
    assert_eq!(values.borrow().saved, 0);
    assert_eq!(values.borrow().row, "first");
    // Escape takes the text back and leaves the dialog open.
    ui.press("escape").unwrap();
    ui.expect_text(&name, "Uno").unwrap();
    ui.expect_absent(&problem).unwrap();
    // A text goes to the view before what the user does next.
    ui.press("ctrl-a").unwrap();
    ui.type_text("First").unwrap();
    ui.click(second).unwrap();
    ui.expect_selected(second, true).unwrap();
    ui.expect_text(&name, "Two").unwrap();
    assert_eq!(values.borrow().names, ["First", "Two"]);

    ui.click(&field("secret")).unwrap();
    ui.type_text("1234").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text(&field("secret"), "hidden").unwrap();
    assert_eq!(values.borrow().secret, "1234");
    ui.click(&field("speed")).unwrap();
    ui.click(&field("speed.1")).unwrap();
    ui.expect_text(&field("speed"), "fast").unwrap();
    ui.click(&field("tags.1")).unwrap();
    ui.expect_text(&field("tags.1"), "on").unwrap();
    assert_eq!(values.borrow().tags, [false, true]);
    ui.click(&field("loud")).unwrap();
    ui.expect_text(&field("loud"), "on").unwrap();
    // The view can ask for the keyboard in a field, whose text is replaced.
    ui.click(save).unwrap();
    assert_eq!(values.borrow().saved, 1);
    ui.expect_focused(&name).unwrap();
    ui.type_text("Second").unwrap();
    ui.press("enter").unwrap();
    assert_eq!(values.borrow().names, ["First", "Second"]);
    ui.press("escape").unwrap();
    ui.expect_absent(&name).unwrap();
}

#[gpui::test]
fn a_configuration_that_the_file_lost_holds_nothing_up(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().join("workspace");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects/workspace");
    copy_dir(&fixture, &root);
    let file = root.join(".retrowork/project.toml");
    let run = |name: &str| {
        format!("\n[[run]]\nname = \"{name}\"\nunit = \"app\"\ntarget = \"bin:app\"\n")
    };
    let rest = fs::read_to_string(&file).unwrap() + &run("Kept");
    let all = rest.clone() + &run("Branch");
    fs::write(&file, &all).unwrap();
    let mut platform = build_platform(&Options {
        settings: Some(folder.path().join("settings.toml")),
        ..Options::default()
    });
    let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
    let args = serde_json::json!({ "directory": root });
    platform.execute(&open, Some(&args)).unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    let part = |id: &str| format!("view.projects.configurations.{id}");
    let (kept, branch) = (part("node.r/Kept"), part("node.r/Branch"));
    let (arguments, title) = (part("field.arguments"), part("form.title"));
    let reason = ".retrowork/project.toml has no configuration Branch now.";
    let close = "dialog.projects.configurations.close";
    ui.allowing(Duration::from_secs(30), |ui| {
        ui.expect_text("toolbar.projects.run-configuration", "Selection: workspace")
    })
    .unwrap();

    // The user learns at once that the configuration is gone which gets a text. The
    // next one, whose arguments are empty, too, does not get it.
    ui.press("alt-shift-f10").unwrap();
    ui.click(&branch).unwrap();
    ui.click(&arguments).unwrap();
    ui.type_text("--typed").unwrap();
    fs::write(&file, &rest).unwrap();
    ui.allowing(Duration::from_secs(10), |ui| {
        ui.expect_text(&part("form.problem"), reason)
    })
    .unwrap();
    ui.expect_absent(&branch).unwrap();
    ui.click(&kept).unwrap();
    ui.expect_text(&title, "Kept").unwrap();
    ui.expect_text(&arguments, "").unwrap();
    ui.click(close).unwrap();
    ui.expect_absent(close).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), rest);

    // So it is with the active one, which the dialog shows first.
    fs::write(&file, &all).unwrap();
    ui.press("alt-shift-f10").unwrap();
    ui.allowing(Duration::from_secs(10), |ui| ui.visible(&branch))
        .unwrap();
    ui.click(&branch).unwrap();
    ui.click(&part("button.use")).unwrap();
    ui.click(close).unwrap();
    ui.expect_absent(close).unwrap();
    ui.press("alt-shift-f10").unwrap();
    ui.expect_text(&title, "Branch").unwrap();
    ui.click(&arguments).unwrap();
    ui.type_text("--typed").unwrap();
    fs::write(&file, &rest).unwrap();
    ui.allowing(Duration::from_secs(10), |ui| {
        ui.expect_text(&part("form.problem"), reason)
    })
    .unwrap();
    ui.press("escape").unwrap();
    ui.expect_absent(close).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), rest);
}

#[gpui::test]
fn each_action_on_the_toolbar_stands_before_what_it_uses(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().join("workspace");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects/workspace");
    copy_dir(&fixture, &root);
    let mut platform = build_platform(&Options {
        settings: Some(folder.path().join("settings.toml")),
        ..Options::default()
    });
    let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
    let args = serde_json::json!({ "directory": root });
    platform.execute(&open, Some(&args)).unwrap();
    let mut driver = Headless::launch_sized(cx, platform, (1500, 900));
    let mut ui = Ui::new(&mut driver);
    ui.allowing(Duration::from_secs(30), |ui| {
        ui.expect_text("toolbar.projects.run-configuration", "Selection: workspace")
    })
    .unwrap();

    let places = [
        "projects.build",
        "projects.build-configuration",
        "projects.run",
        "projects.run-configuration",
        "rust.debug",
        "projects.test",
        "projects.test-configuration",
        "projects.rerun-last",
        "projects.stop",
    ]
    .map(|item| ui.visible(&format!("toolbar.{item}")).unwrap().bounds);
    let gaps: Vec<f32> = (places.windows(2))
        .map(|pair| pair[1].x - pair[0].x - pair[0].width)
        .collect();
    let (within, between) = (
        [gaps[0], gaps[2], gaps[5]],
        [gaps[1], gaps[3], gaps[4], gaps[6], gaps[7]],
    );
    let widest = within.into_iter().fold(0., f32::max);
    assert!(within.into_iter().all(|gap| gap >= 0.), "{gaps:?}");
    assert!(between.into_iter().all(|gap| gap > widest), "{gaps:?}");
}

/// Writes a project with three tests that fail and one that does not.
fn write_trio(root: &Path) {
    fs::create_dir_all(root.join("src")).unwrap();
    let manifest = "[package]\nname = \"trio\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";
    fs::write(root.join("Cargo.toml"), manifest).unwrap();
    let source = "#[test]\nfn good() {}\n\n#[test]\nfn one() {\n    panic!();\n}\n\n\
                  #[test]\nfn two() {\n    panic!();\n}\n\n#[test]\nfn three() {\n    panic!();\n}\n";
    fs::write(root.join("src/lib.rs"), source).unwrap();
}

#[gpui::test]
fn chosen_tests_get_a_name_and_run_by_it_after_a_restart(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().join("trio");
    write_trio(&root);
    let options = Options {
        settings: Some(folder.path().join("settings.toml")),
        state_dir: Some(folder.path().join("state")),
        ..Options::default()
    };
    let mut platform = build_platform(&options);
    let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
    let args = serde_json::json!({ "directory": root });
    platform.execute(&open, Some(&args)).unwrap();
    let mut first = Headless::launch_sized(cx, platform, (1200, 780));
    let mut ui = Ui::new(&mut first);
    let builds = "toolbar.projects.build-configuration";
    let tests = "toolbar.projects.test-configuration";
    let action = |name: &str| format!("view.projects.tests.action.projects.{name}");
    let slowly = Duration::from_secs(60);
    let results = |ui: &mut Ui<'_>, label: &str| {
        let shown = ui.allowing(slowly, |ui| {
            ui.wait_for(label, |window| {
                window
                    .find("view.projects.tests.node.run")
                    .is_some_and(|row| row.label == label)
            })
        });
        shown.unwrap();
    };
    ui.allowing(slowly, |ui| ui.expect_text(tests, "Selection: trio"))
        .unwrap();
    ui.click(builds).unwrap();
    ui.click(&format!("{builds}.Release")).unwrap();
    ui.press("alt-f6").unwrap();
    results(&mut ui, "Test trio: 3 failed, 1 passed [failed]");
    ui.click(&action("rerun-failed-tests")).unwrap();
    results(&mut ui, "Test lib trio: 3 failed [failed]");
    ui.click(&action("save-test-configuration")).unwrap();
    ui.expect_text("dialog.save-test-configuration.name", "trio")
        .unwrap();
    ui.type_text("Quick").unwrap();
    ui.press("enter").unwrap();
    ui.expect_absent("dialog.save-test-configuration.name")
        .unwrap();
    ui.click(tests).unwrap();
    ui.click(&format!("{tests}.Quick")).unwrap();
    ui.expect_text(tests, "Quick").unwrap();
    ui.click(builds).unwrap();
    ui.click(&format!("{builds}.Debug")).unwrap();
    ui.expect_text(builds, "Debug").unwrap();
    first.quit();

    let mut second = Headless::launch_sized(cx, build_platform(&options), (1200, 780));
    let mut ui = Ui::new(&mut second);
    ui.allowing(slowly, |ui| ui.expect_text(tests, "Quick"))
        .unwrap();
    let described = "Test Quick: lib trio (trio) with Release, 3 tests (Alt+F6)";
    ui.expect_tooltip("toolbar.projects.test", described)
        .unwrap();
    let mark = ui.trace_mark().unwrap();
    ui.press("alt-f6").unwrap();
    results(&mut ui, "Test lib trio: 3 failed [failed]");
    ui.expect_trace(mark, &[("task.started", "--lib --release")])
        .unwrap();
    // The rows are found by the order in which the tests ended.
    ui.wait_for("the three tests", |window| {
        let rows = (0..3).map(|test| format!("view.projects.tests.node.test:0:{test}"));
        let labels: BTreeSet<_> = rows
            .filter_map(|row| Some(window.find(&row)?.label.clone()))
            .collect();
        labels
            == ["one [failed]", "three [failed]", "two [failed]"]
                .map(String::from)
                .into()
    })
    .unwrap();
}

#[gpui::test]
fn one_click_repeats_the_chosen_tests_as_they_ran(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().join("trio");
    write_trio(&root);
    let mut platform = build_platform(&Options {
        settings: Some(folder.path().join("settings.toml")),
        ..Options::default()
    });
    let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
    let args = serde_json::json!({ "directory": root });
    platform.execute(&open, Some(&args)).unwrap();
    let mut driver = Headless::launch_sized(cx, platform, (1200, 780));
    let mut ui = Ui::new(&mut driver);
    let builds = "toolbar.projects.build-configuration";
    let last = "toolbar.projects.rerun-last";
    let run = "view.projects.tests.node.run";
    let action = |name: &str| format!("view.projects.tests.action.projects.{name}");
    let slowly = Duration::from_secs(60);
    ui.allowing(slowly, |ui| ui.expect_text(builds, "Debug"))
        .unwrap();
    ui.expect_tooltip(
        last,
        "Rerun Last (Ctrl+F6)\nnothing was built, run or tested yet",
    )
    .unwrap();

    let choose = |ui: &mut Ui<'_>, name: &str| {
        ui.click(builds).unwrap();
        ui.click(&format!("{builds}.{name}")).unwrap();
        ui.expect_text(builds, name).unwrap();
    };
    let results = |ui: &mut Ui<'_>, label: &str| {
        let shown = ui.allowing(slowly, |ui| {
            ui.wait_for(label, |window| {
                window.find(run).is_some_and(|row| row.label == label)
            })
        });
        shown.unwrap();
    };
    choose(&mut ui, "Release");
    ui.click("toolbar.projects.test").unwrap();
    results(&mut ui, "Test trio: 3 failed, 1 passed [failed]");
    // The pane says in words what can run again.
    let words = |ui: &mut Ui<'_>, name: &str| {
        let button = ui.visible(&action(name)).unwrap();
        assert_eq!(button.visible, Some(button.bounds), "{name}");
        button.label
    };
    assert_eq!(words(&mut ui, "rerun-all-tests"), "Rerun All");
    assert_eq!(words(&mut ui, "rerun-failed-tests"), "Rerun Failed (3)");
    ui.click(&action("rerun-failed-tests")).unwrap();
    results(&mut ui, "Test lib trio: 3 failed [failed]");

    choose(&mut ui, "Debug");
    let described = "Rerun Last: Test lib trio (trio) with Release, 3 tests (Ctrl+F6)";
    ui.expect_tooltip(last, described).unwrap();
    let mark = ui.trace_mark().unwrap();
    ui.click(last).unwrap();
    ui.allowing(slowly, |ui| {
        ui.expect_trace(
            mark,
            &[
                ("ui.activate", last),
                ("task.started", "--lib --release"),
                ("task.finished", "Test lib trio: failed (exit code 101)"),
            ],
        )
    })
    .unwrap();
    results(&mut ui, "Test lib trio: 3 failed [failed]");
    ui.expect_trace_count(mark, "dialog.opened", "", 0).unwrap();

    // The right dock is narrow, and still shows its buttons and those of the pane.
    ui.click("menu.window").unwrap();
    ui.click("menu.window.show-on-right").unwrap();
    ui.click("menu.window.show-on-right.projects.tests")
        .unwrap();
    let whole = |window: &UiSnapshot, id: &str| {
        (window.find(id)).is_some_and(|node| node.visible == Some(node.bounds))
    };
    let (all, failed) = (action("rerun-all-tests"), action("rerun-failed-tests"));
    let save = action("save-test-configuration");
    let hide = "dock.right.hide";
    ui.wait_for("the buttons of the right dock", |window| {
        ["dock.right.close", hide, &all, &failed, &save]
            .iter()
            .all(|id| whole(window, id))
    })
    .unwrap();
    assert_eq!(words(&mut ui, "rerun-failed-tests"), "Rerun Failed (3)");
    ui.click(hide).unwrap();
    ui.expect_absent("dock.right").unwrap();

    // Without failures only all tests can run again.
    fs::write(root.join("src/lib.rs"), "#[test]\nfn good() {}\n").unwrap();
    ui.click("toolbar.projects.test").unwrap();
    results(&mut ui, "Test trio: 1 passed [passed]");
    let failed = ui.visible(&action("rerun-failed-tests")).unwrap();
    assert_eq!(failed.label, "Rerun Failed");
    assert_eq!(
        failed.disabled_reason.as_deref(),
        Some("no test failed in the last run")
    );
}
