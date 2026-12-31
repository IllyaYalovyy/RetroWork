//! The terminal in the window, with a real shell.

use super::*;

const SCREEN: &str = "view.terminal.screen";

fn expect_prompt(ui: &mut Ui<'_>) {
    ui.wait_for("a shell that waits for a command", |frame| {
        (frame.text(SCREEN)).is_some_and(|text| text.trim_end().ends_with('$'))
    })
    .unwrap();
}

#[gpui::test]
fn a_shell_in_the_window_takes_the_keys_and_leads_to_files(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap().join("project");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.txt"), "one\ntwo\n").unwrap();
    let settings = folder.path().join("settings.toml");
    fs::write(&settings, "[terminal]\nshell = \"/bin/sh\"\n").unwrap();
    let mut platform = Platform::builder()
        .user_settings(settings)
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(retrowork_terminal::TerminalModule)
        .module(retrowork_terminal_view::TerminalViewModule)
        .build();
    let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
    let args = serde_json::json!({ "directory": root });
    platform.execute(&open, Some(&args)).unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);

    ui.press("ctrl-`").unwrap();
    ui.expect_focused(SCREEN).unwrap();
    expect_prompt(&mut ui);
    // Ctrl+W deletes a word there instead of closing a tab.
    ui.type_text("echo a.txt:$((1+1)) more").unwrap();
    ui.press("ctrl-w").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text_contains(SCREEN, "\na.txt:2\n").unwrap();
    ui.click("view.terminal.link.0").unwrap();
    ui.expect_text("doc.source", "two").unwrap();
    ui.expect_focused("doc.source").unwrap();

    // The menu starts another terminal, and each has a tab then.
    ui.right_click(SCREEN).unwrap();
    ui.click("context.view.terminal.new").unwrap();
    ui.expect_count("view.terminal.tab.", 4).unwrap();
    ui.expect_focused(SCREEN).unwrap();
    expect_prompt(&mut ui);
    ui.type_text("exit").unwrap();
    ui.press("enter").unwrap();
    ui.expect_count("view.terminal.tab.", 0).unwrap();
    ui.expect_text_contains(SCREEN, "a.txt:2").unwrap();

    // The shortcut hides the terminal that has the keyboard.
    ui.expect_focused(SCREEN).unwrap();
    ui.press("ctrl-`").unwrap();
    ui.expect_absent(SCREEN).unwrap();
    ui.expect_focused("doc.source").unwrap();
}

#[gpui::test]
fn a_click_on_the_tab_of_a_pane_gives_it_the_keyboard(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap().join("project");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.txt"), "one\n").unwrap();
    fs::write(root.join("b.txt"), "two\n").unwrap();
    let settings = folder.path().join("settings.toml");
    fs::write(&settings, "[terminal]\nshell = \"/bin/sh\"\n").unwrap();
    let mut platform = Platform::builder()
        .user_settings(settings)
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(retrowork_terminal::TerminalModule)
        .module(retrowork_terminal_view::TerminalViewModule)
        .build();
    let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
    let args = serde_json::json!({ "directory": root });
    platform.execute(&open, Some(&args)).unwrap();
    // Gives the Output a text.
    let list = CommandId::literal(retrowork_platform::core::COMMAND_LIST_MODULES);
    platform.execute(&list, None).unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);

    // A tree takes the arrow keys.
    ui.click("dock.left.tab.projects.files").unwrap();
    ui.press("end").unwrap();
    ui.press("enter").unwrap();
    ui.expect_focused("doc.source").unwrap();

    // The click starts the first shell, and later finds the tab in front.
    const TERMINAL: &str = "dock.bottom.tab.terminal";
    ui.click(TERMINAL).unwrap();
    ui.expect_focused(SCREEN).unwrap();
    expect_prompt(&mut ui);
    ui.click("doc.source").unwrap();
    ui.click(TERMINAL).unwrap();
    ui.expect_focused(SCREEN).unwrap();
    ui.type_text("echo $((6*7))").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text_contains(SCREEN, "\n42\n").unwrap();

    // A text is what Ctrl+F searches then.
    ui.click("dock.bottom.tab.output").unwrap();
    ui.press("ctrl-f").unwrap();
    ui.type_text("retrowork.terminal").unwrap();
    ui.expect_text("view.output.messages.find.query", "retrowork.terminal")
        .unwrap();
}

#[gpui::test]
fn a_failed_build_leaves_the_keyboard_in_the_pane_that_has_it(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap().join("project");
    fs::create_dir_all(root.join("src")).unwrap();
    let manifest = "[package]\nname = \"orbit\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";
    fs::write(root.join("Cargo.toml"), manifest).unwrap();
    // It goes on when the test says so, and fails until there is a schema. Its warning is
    // listed while it runs.
    let script = "fn main() {\n    let unused = 1;\n    println!(\"cargo:rerun-if-changed=release\");\n    \
                  while !std::path::Path::new(\"release\").exists() {\n        \
                  std::thread::sleep(std::time::Duration::from_millis(10));\n    }\n    \
                  std::fs::read(\"schema\").unwrap();\n}\n";
    fs::write(root.join("build.rs"), script).unwrap();
    let source = "pub fn hours() -> u64 { \"1\" }";
    fs::write(root.join("src/lib.rs"), source).unwrap();
    let settings = folder.path().join("settings.toml");
    fs::write(&settings, "[terminal]\nshell = \"/bin/sh\"\n").unwrap();
    let mut platform = Platform::builder()
        .user_settings(settings)
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(retrowork_cargo::CargoModule)
        .module(retrowork_terminal::TerminalModule)
        .module(retrowork_terminal_view::TerminalViewModule)
        .build();
    let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
    let args = serde_json::json!({ "directory": root });
    platform.execute(&open, Some(&args)).unwrap();
    let platform = open_test_source(platform, &root.join("src/lib.rs"));
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("status.message", "Opened orbit")
        .unwrap();
    let build = |ui: &mut Ui<'_>| {
        ui.click("doc.source").unwrap();
        ui.press("ctrl-home").unwrap();
        ui.click("toolbar.projects.build").unwrap();
        ui.expect_text_contains("status.message", "running")
            .unwrap();
    };
    let fail = |ui: &mut Ui<'_>| {
        fs::write(root.join("release"), "").unwrap();
        ui.expect_text_contains("status.message", "failed").unwrap();
        fs::remove_file(root.join("release")).unwrap();
    };

    // The user types into the terminal when the build ends.
    build(&mut ui);
    ui.press("ctrl-`").unwrap();
    ui.expect_focused(SCREEN).unwrap();
    expect_prompt(&mut ui);
    ui.type_text("echo ke").unwrap();
    fail(&mut ui);
    ui.expect_focused(SCREEN).unwrap();
    ui.type_text("pt").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text_contains(SCREEN, "\nkept\n").unwrap();
    ui.expect_text("doc.source", source).unwrap();
    // The output is a click away.
    ui.click("status.message").unwrap();
    ui.expect_text("view.output.action.output.source", "Build")
        .unwrap();

    // The user searches in the output when the build ends with an error of the compiler.
    fs::write(root.join("schema"), "").unwrap();
    build(&mut ui);
    ui.click("dock.bottom.tab.output").unwrap();
    ui.press("ctrl-f").unwrap();
    ui.type_text("mis").unwrap();
    fail(&mut ui);
    ui.type_text("matched").unwrap();
    ui.expect_text("view.projects.output.find.query", "mismatched")
        .unwrap();
    ui.expect_text("doc.source", source).unwrap();

    // A list gives way to the output, which gets its keyboard.
    ui.press("escape").unwrap();
    fs::remove_file(root.join("schema")).unwrap();
    build(&mut ui);
    ui.click("dock.bottom.tab.projects.problems").unwrap();
    ui.expect_present("view.projects.problems.row.0").unwrap();
    // The list has the keyboard once there is something in it.
    ui.click("dock.bottom.tab.projects.problems").unwrap();
    fail(&mut ui);
    ui.expect_selected("dock.bottom.tab.output", true).unwrap();
    ui.expect_focused("view.projects.output.lines").unwrap();
    ui.type_text("z").unwrap();
    ui.expect_text("doc.source", source).unwrap();
    fs::write(root.join("schema"), "").unwrap();

    // Problems come to the front if the user hid the dock and works in the editor.
    build(&mut ui);
    ui.press("ctrl-j").unwrap();
    ui.expect_absent("dock.bottom").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    fail(&mut ui);
    ui.expect_selected("dock.bottom.tab.projects.problems", true)
        .unwrap();
    ui.type_text("x").unwrap();
    ui.expect_text("doc.source", &format!("x{source}")).unwrap();
}
