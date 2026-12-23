//! Browses the crate modules of a project in an installed application.

use super::*;

/// Opens a project in an installed application and follows its library's
/// modules into a nested file.
pub fn browse_installed_modules(ui: &mut Ui<'_>) -> Outcome {
    open_project(ui, "module-tree", "module-tree")?;
    prepare_module_tree(ui)?;
    expand_module_tree(ui)?;
    let nested = project_node(&format!("{LIB_MODULES}/mod/nested:1"));
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_label(ui, &nested, "nested")
    })?;
    reveal_project_item(ui, &nested)?;
    if ui.visible(&nested)?.value.as_deref() == Some("collapsed") {
        ui.click(&nested)?;
    }
    let deeper = format!("{nested}/deeper:1");
    reveal_project_item(ui, &deeper)?;
    ui.double_click(&deeper)?;
    expect_module_source(ui, "nested/deeper.rs", "pub fn value", "Ln 1, Col 1")?;
    ui.checkpoint("installed-modules")
}
