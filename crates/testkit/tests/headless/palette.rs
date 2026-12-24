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
