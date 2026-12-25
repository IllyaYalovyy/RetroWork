//! The command palette and the keyboard shortcuts it shows.

use super::*;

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
        cx.status_menu("test.tools", 0, MenuId::literal(MENU_TOOLS), |_| {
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
    ui.click("test.tools").unwrap();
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
    ui.click("test.tools").unwrap();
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
fn command_palette_runs_commands_by_keyboard_and_pointer(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let mut driver = palette_window(cx, directory.path());
    if let Err(error) = scenarios::run_commands_from_the_palette(&mut Ui::new(&mut driver)) {
        panic!("the command palette workflow failed: {error}");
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

/// A window with an editable source and a keymap file of its own.
fn configurable_window(cx: &mut TestAppContext, folder: &Path) -> Headless {
    let source = folder.join("source.txt");
    fs::write(&source, "Some text").unwrap();
    let platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .user_settings(folder.join("settings.toml"))
        .build();
    Headless::launch(cx, open_test_source(platform, &source))
}

/// Element ids of the entries the palette shows, from the top.
fn listed(snapshot: &UiSnapshot) -> Vec<String> {
    let mut rows = snapshot.with_prefix("palette.item.");
    rows.sort_by(|a, b| a.bounds.y.total_cmp(&b.bounds.y));
    (rows.into_iter())
        .map(|row| row.id.trim_start_matches("palette.item.").to_owned())
        .collect()
}

#[gpui::test]
fn pinned_and_recent_commands_come_first_in_the_palette(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let mut driver = configurable_window(cx, folder.path());
    let mut ui = Ui::new(&mut driver);
    let output = "workbench.show-shortcuts";
    let theme = "workbench.choose-theme~dark";

    // By keyboard and by the button of the highlighted row.
    ui.press("ctrl-shift-p").unwrap();
    ui.type_text("dark").unwrap();
    ui.expect_selected(&format!("palette.item.{theme}"), true)
        .unwrap();
    ui.press("alt-p").unwrap();
    ui.expect_text_contains("status.message", "Pinned View › Theme: Dark")
        .unwrap();
    ui.press("ctrl-a").unwrap();
    ui.type_text("keyboard shortcuts").unwrap();
    ui.expect_selected(&format!("palette.item.{output}"), true)
        .unwrap();
    ui.click("palette.pin").unwrap();
    ui.expect_focused("palette.query").unwrap();
    // The theme is run, which makes it recent as well.
    ui.press("ctrl-a").unwrap();
    ui.type_text("theme light").unwrap();
    ui.expect_selected("palette.item.workbench.choose-theme~light", true)
        .unwrap();
    ui.press("enter").unwrap();
    ui.expect_absent("palette.query").unwrap();
    assert!(
        fs::read_to_string(folder.path().join("settings.toml"))
            .unwrap()
            .contains("theme = \"light\"")
    );

    ui.press("ctrl-shift-p").unwrap();
    ui.wait_for("the pinned entries, then the recent one", |snapshot| {
        listed(snapshot).starts_with(&[
            theme.into(),
            output.into(),
            "workbench.choose-theme~light".into(),
        ])
    })
    .unwrap();
    ui.press("alt-p").unwrap();
    ui.wait_for("the entry without its pin", |snapshot| {
        listed(snapshot)
            .first()
            .is_some_and(|first| first == output)
    })
    .unwrap();
}

#[gpui::test]
fn a_shortcut_is_changed_by_pressing_the_new_keys(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let keymap = folder.path().join("keymap.toml");
    let text = || fs::read_to_string(&keymap).unwrap_or_default();
    let mut driver = configurable_window(cx, folder.path());
    let mut ui = Ui::new(&mut driver);

    // From the palette. Keys that type text or run something are not lost on
    // the way.
    ui.press("ctrl-shift-p").unwrap();
    ui.type_text("keyboard shortcuts").unwrap();
    ui.expect_selected("palette.item.workbench.show-shortcuts", true)
        .unwrap();
    ui.press("alt-enter").unwrap();
    ui.expect_focused("shortcut.keys").unwrap();
    ui.expect_text("shortcut.keys", "Ctrl+Alt+Shift+K").unwrap();
    ui.press("k").unwrap();
    ui.expect_text_contains("shortcut.message", "would intercept")
        .unwrap();
    ui.press("ctrl-c").unwrap();
    ui.expect_text_contains("shortcut.message", "use Ctrl+C to copy")
        .unwrap();
    ui.press("ctrl-shift-p").unwrap();
    ui.expect_text_contains("shortcut.message", "Ctrl+Shift+P runs Command Palette… now")
        .unwrap();
    ui.press("ctrl-;").unwrap();
    ui.expect_text("shortcut.message", "Ctrl+; is free")
        .unwrap();
    ui.press("enter").unwrap();
    ui.expect_absent("shortcut.keys").unwrap();
    for scope in ["workbench", "editor"] {
        let line = format!("{scope}.\"workbench.show-shortcuts\" = \"ctrl-;\"\n");
        assert!(text().contains(&line), "{}", text());
    }

    // The new keys work, and the document lists them.
    let mark = ui.trace_mark().unwrap();
    ui.press("ctrl-;").unwrap();
    ui.expect_trace(mark, &[("command.executed", "workbench.show-shortcuts")])
        .unwrap();
    let row = "doc.shortcut.workbench.show-shortcuts";
    ui.expect_text(row, "Workbench: Ctrl+; (User) · Editor: Ctrl+; (User)")
        .unwrap();

    // From the document: another command takes the keys over.
    ui.click("doc.shortcut-search").unwrap();
    ui.type_text("command palette").unwrap();
    ui.click("doc.shortcut.workbench.command-palette").unwrap();
    ui.expect_focused("shortcut.keys").unwrap();
    ui.press("ctrl-alt-shift-k").unwrap();
    ui.expect_text("shortcut.message", "Ctrl+Alt+Shift+K is free")
        .unwrap();
    ui.press("ctrl-;").unwrap();
    ui.expect_text_contains(
        "shortcut.message",
        "Ctrl+; runs Keyboard Shortcuts now. It will run Command Palette… instead.",
    )
    .unwrap();
    ui.click("shortcut.save").unwrap();
    ui.expect_absent("shortcut.keys").unwrap();
    let mark = ui.trace_mark().unwrap();
    ui.press("ctrl-;").unwrap();
    ui.expect_trace(mark, &[("command.executed", "workbench.command-palette")])
        .unwrap();
    ui.press("escape").unwrap();

    // Without a shortcut, and with its default again.
    for (button, summary) in [
        (
            "shortcut.remove",
            "Workbench: Unbound (User) · Editor: Unbound (User)",
        ),
        (
            "shortcut.default",
            "Workbench: Ctrl+Shift+P (Default) · Editor: Ctrl+Shift+P (Default)",
        ),
    ] {
        ui.click("doc.shortcut.workbench.command-palette").unwrap();
        ui.expect_focused("shortcut.keys").unwrap();
        ui.click(button).unwrap();
        ui.expect_absent("shortcut.keys").unwrap();
        ui.expect_text("doc.shortcut.workbench.command-palette", summary)
            .unwrap();
    }
    assert!(!text().contains("command-palette"), "{}", text());
}

#[gpui::test]
fn hidden_commands_leave_the_palette_until_they_are_shown_again(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let mut driver = configurable_window(cx, folder.path());
    let mut ui = Ui::new(&mut driver);
    let command = "palette.item.workbench.list-modules";
    ui.press("ctrl-shift-p").unwrap();
    ui.type_text("list modules").unwrap();
    ui.expect_selected(command, true).unwrap();
    ui.press("alt-h").unwrap();
    ui.expect_absent(command).unwrap();
    ui.expect_text("palette.empty", "No matching command")
        .unwrap();

    // The hidden ones have a list of their own, where the same key shows them.
    ui.press("ctrl-a").unwrap();
    ui.press("backspace").unwrap();
    ui.click("palette.hidden").unwrap();
    ui.expect_focused("palette.query").unwrap();
    ui.expect_text("palette.count", "1 of 1 commands").unwrap();
    ui.expect_selected(command, true).unwrap();
    ui.click("palette.hide").unwrap();
    ui.expect_absent(command).unwrap();
    ui.click("palette.hidden").unwrap();
    ui.type_text("list modules").unwrap();
    ui.expect_selected(command, true).unwrap();
}
