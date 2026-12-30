//! Forms: how what the user makes of a field reaches the view.

use super::*;
use retrowork_platform::{
    FieldInput, FieldValue, FormField, FormModel, FormSection, InputAction, TreeModel, TreeNode,
};
use std::cell::RefCell;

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
        "projects.stop",
    ]
    .map(|item| ui.visible(&format!("toolbar.{item}")).unwrap().bounds);
    let gaps: Vec<f32> = (places.windows(2))
        .map(|pair| pair[1].x - pair[0].x - pair[0].width)
        .collect();
    let (within, between) = ([gaps[0], gaps[2]], [gaps[1], gaps[3], gaps[4], gaps[5]]);
    let widest = within.into_iter().fold(0., f32::max);
    assert!(within.into_iter().all(|gap| gap >= 0.), "{gaps:?}");
    assert!(between.into_iter().all(|gap| gap > widest), "{gaps:?}");
}
