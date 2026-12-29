//! The release build installed with the install script, run outside the
//! checkout with the packages it ships and with separately located ones.

use super::*;

pub(super) const SCENARIO: NativeScenario = NativeScenario {
    name: "installed-application",
    proves: "launches outside the checkout, browses the nested modules of a crate, opens and closes About, and runs the bundled and separately installed process example commands",
    crates: &["retrowork-plugin-sample"],
    run: NativeRun::Installed {
        bundled,
        external: installed_application,
    },
    checkpoints: &[
        "bundled-plugin-output",
        "installed-modules",
        "about-build",
        "plugin-output",
    ],
};

/// Runs the process sample and browses the modules of a crate with the
/// packages the installation ships.
fn bundled(ui: &mut Ui<'_>) -> Outcome {
    run_process_sample(ui)?;
    ui.checkpoint("bundled-plugin-output")?;
    browse_installed_modules(ui)
}

/// Opens a project in an installed application and follows its library's
/// modules into a nested file.
pub fn browse_installed_modules(ui: &mut Ui<'_>) -> Outcome {
    open_project(ui, "module-tree", "module-tree")?;
    prepare_module_tree(ui)?;
    expand_module_tree(ui)?;
    let nested = project_node(&format!("{LIB_MODULES}/mod/nested:1"));
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        reveal_project_item(ui, &nested)
    })?;
    expect_label(ui, &nested, "nested")?;
    if ui.visible(&nested)?.value.as_deref() == Some("collapsed") {
        ui.click(&nested)?;
    }
    let deeper = format!("{nested}/deeper:1");
    reveal_project_item(ui, &deeper)?;
    ui.double_click(&deeper)?;
    expect_module_source(ui, "nested/deeper.rs", "pub fn value", "Ln 1, Col 1")?;
    ui.checkpoint("installed-modules")
}

fn process_plugin_action(ui: &mut Ui<'_>) -> Outcome {
    run_process_sample(ui)?;
    ui.checkpoint("plugin-output")
}

/// Opens a sample log and verifies the process package's visible result.
pub fn run_process_sample(ui: &mut Ui<'_>) -> Outcome {
    open_auth(ui)?;
    ui.press("ctrl-1")?;
    ui.expect_text("doc.summary", "3 of 12 records")?;

    let mark = ui.trace_mark()?;
    ui.click("menu.tools")?;
    ui.click("menu.tools.top-components")?;
    // The plugin sees what the user sees: the filtered records.
    ui.expect_output_contains("Top components in auth.log (3 records shown):")?;
    ui.expect_output_contains("2  auth.db")?;
    ui.expect_output_contains("1  auth.session")?;
    ui.expect_text("status.message", "Top components: 2 found")?;
    ui.expect_trace(
        mark,
        &[
            ("plugin.invoked", "sample.top-components"),
            ("plugin.completed", "sample.top-components"),
        ],
    )
}

/// Opens About from the Help menu and waits for the build details to render.
pub fn open_about_dialog(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click("menu.help.about")?;
    ui.expect_present("dialog.retrowork.about.close")?;
    ui.expect_trace(mark, &[("dialog.opened", "retrowork.about")])
}

/// Exercises the installed workbench and the separately located sample packages.
fn installed_application(ui: &mut Ui<'_>) -> Outcome {
    const CLOSE: &str = "dialog.retrowork.about.close";
    ui.click("menu.help")?;
    open_about_dialog(ui)?;
    let version: String = serde_json::from_str(&ui.read_file("installed-version.json")?)
        .map_err(|error| format!("read installed CLI version: {error}"))?;
    for (index, line) in version.lines().enumerate() {
        let id = format!("view.retrowork.about.line.{index}");
        ui.expect_text(&id, line)?;
    }
    ui.checkpoint("about-build")?;
    ui.click(CLOSE)?;
    ui.expect_absent(CLOSE)?;
    ui.click("menu.help")?;
    open_about_dialog(ui)?;
    ui.press("escape")?;
    ui.expect_absent(CLOSE)?;
    process_plugin_action(ui)
}
