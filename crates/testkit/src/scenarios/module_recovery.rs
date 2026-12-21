//! The project tree explains why crate modules are missing and reads them again.

use super::*;

/// Opens crates while the application's executable is missing, then restores it.
pub const MODULE_RECOVERY: &str = "module-analysis-recovery";
/// Drops the click on Retry module analysis.
pub const DROPPED_MODULE_RETRY: &str = "dropped-pointer-retrying-modules";
/// The application's own executable, which also analyzes modules.
pub const APPLICATION: &str = "application/retrowork";
const MOVED: &str = "application/moved-away";
const PROJECT: &str = "module-recovery";
const LIBRARY: &str = "target:module-recovery:lib:module_recovery";
const BINARY: &str = "target:module-recovery:bin:module-recovery";
const ROOT_FAILURE: &str = "source-trees/target:module-recovery:lib:module_recovery/";
/// A disabled inline module whose child lives in another file, five inline
/// modules below the binary's root: as deep as a page of modules goes.
const GATED: &str =
    "source-trees/target:module-recovery:bin:module-recovery/mod/a:1/b:1/c:1/d:1/e:1/gated:1";

/// The rows that explain a failure below `parent` and offer to retry.
struct Failure {
    heading: String,
    retry: String,
    reason: String,
}

impl Failure {
    fn at(parent: &str) -> Self {
        let row = |name| project_node(&format!("{parent}{name}"));
        Self {
            heading: row("status"),
            retry: row("retry"),
            reason: row("reason"),
        }
    }

    /// Waits for the whole explanation of the missing program and requires
    /// each row to be readable in full.
    fn expect(&self, ui: &mut Ui<'_>) -> Outcome {
        ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
            expect_label(ui, &self.retry, "Retry module analysis")
        })?;
        expect_label(
            ui,
            &self.heading,
            "Module analysis unavailable. Reinstall or rebuild RetroWork, then retry.",
        )?;
        expect_label(ui, &self.reason, "Cannot open /")?;
        ui.wait_for("the missing program", |snapshot| {
            (snapshot.find(&self.reason))
                .is_some_and(|row| (row.label).contains("/retrowork: No such file or directory"))
        })?;
        let line = ui.visible(&project_node(LIBRARY))?.bounds.height;
        for id in [&self.reason, &self.retry, &self.heading] {
            reveal_project_item(ui, id)?;
            let dock = ui.visible("dock.left")?.bounds;
            let row = ui.visible(id)?.bounds;
            if row.height < 2. * line || row.x + row.width > dock.x + dock.width + 0.5 {
                return Err(format!("`{id}` is cut off: row {row:?} in dock {dock:?}"));
            }
        }
        // Three words need many lines only when the label has no room.
        let retry = ui.visible(&self.retry)?.bounds;
        if retry.height > 2. * line + 0.5 {
            return Err(format!(
                "`{}` has no room for its words: {retry:?}",
                self.retry
            ));
        }
        Ok(())
    }

    /// Clicks the retry row once, proving the pointer reached it.
    fn click(&self, ui: &mut Ui<'_>) -> Outcome {
        let mark = ui.trace_mark()?;
        ui.click(&self.retry)?;
        let node = (self.retry)
            .strip_prefix("view.projects.tree.node.")
            .expect("a Projects row");
        ui.expect_trace(mark, &[("project.source-tree-opened", node)])
    }
}

/// Discloses the target `row` by its marker.
fn toggle_target(ui: &mut Ui<'_>, row: &str) -> Outcome {
    let row = project_node(row);
    reveal_project_item(ui, &row)?;
    let mark = ui.trace_mark()?;
    ui.click(&format!("{row}.disclosure"))?;
    let node = row
        .strip_prefix("view.projects.tree.node.")
        .expect("a Projects row");
    ui.expect_trace(mark, &[("project.source-tree-toggled", node)])
}

/// Opens the library while its modules cannot be read, and requires the whole
/// explanation and the retry row to be in view.
pub fn explain_missing_worker(ui: &mut Ui<'_>) -> Outcome {
    open_project(ui, PROJECT, PROJECT)?;
    ui.click(PROJECTS_TAB)?;
    toggle_target(ui, LIBRARY)?;
    Failure::at(ROOT_FAILURE).expect(ui)
}

/// Clicks the library's retry row once.
pub fn retry_modules(ui: &mut Ui<'_>) -> Outcome {
    Failure::at(ROOT_FAILURE).click(ui)
}

/// The modules stay unread after a click that did not arrive.
pub fn expect_modules_unread(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_no_trace(0, "project.source-tree-opened")?;
    Failure::at(ROOT_FAILURE).expect(ui)
}

/// A retry while the program is still missing explains the same problem again.
pub fn expect_modules_unread_after_retry(ui: &mut Ui<'_>) -> Outcome {
    let failure = Failure::at(ROOT_FAILURE);
    ui.expect_absent(&failure.retry)?;
    failure.expect(ui)
}

/// Opens a file from Files and shows a source error on the crate beside the
/// explanation.
pub fn use_project_without_modules(ui: &mut Ui<'_>) -> Outcome {
    ui.checkpoint("worker-missing")?;
    browse_files(ui, "src")?;
    let file = file_node("src/lib.rs");
    reveal_project_item(ui, &file)?;
    ui.double_click(&file)?;
    ui.wait_for("lib.rs open at its start", |snapshot| {
        (snapshot.text("doc.source")).is_some_and(|text| text.contains("pub mod shapes;"))
            && (snapshot.text("doc.position"))
                .is_some_and(|text| text.contains(" · Ln 1, Col 1 · "))
    })?;
    add_missing_module(ui)?;
    ui.click(PROJECTS_TAB)?;
    expect_error_badge(ui, &project_node(LIBRARY))?;
    // The edit asks for the modules once more.
    Failure::at(ROOT_FAILURE).expect(ui)?;
    ui.expect_text_contains("doc.diagnostics", "unresolved module")?;
    ui.checkpoint("source-error-beside-explanation")?;
    remove_missing_module(ui)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.wait_for("the source error to clear", |snapshot| {
            (snapshot.find(&project_node(LIBRARY)))
                .is_some_and(|row| row.label == "lib module_recovery")
                && snapshot.find(&Failure::at(ROOT_FAILURE).retry).is_some()
        })
        .map(drop)
    })
}

/// Closes the library and opens the binary down to its disabled module, where
/// the missing program leaves the descendants in other files unread.
pub fn explain_nested_failure(ui: &mut Ui<'_>) -> Outcome {
    toggle_target(ui, LIBRARY)?;
    toggle_target(ui, BINARY)?;
    let mut module = format!("source-trees/{BINARY}/mod");
    for name in ["a", "b", "c", "d", "e", "gated"] {
        module = format!("{module}/{name}:1");
        let row = project_node(&module);
        ui.allowing(RUST_ANALYZER_PATIENCE, |ui| expect_label(ui, &row, name))?;
        reveal_project_item(ui, &row)?;
        ui.click(&row)?;
        ui.expect_text(&row, "expanded")?;
    }
    expect_label(ui, &project_node(GATED), "gated (inactive)")?;
    Failure::at(&format!("{GATED}/")).expect(ui)?;
    ui.checkpoint("nested-failure")
}

pub(super) fn module_recovery(ui: &mut Ui<'_>) -> Outcome {
    ui.change_file(APPLICATION, FileChange::Rename(MOVED))?;
    explain_missing_worker(ui)?;
    use_project_without_modules(ui)?;

    // Retrying too early explains the same problem again.
    retry_modules(ui)?;
    expect_modules_unread_after_retry(ui)?;
    explain_nested_failure(ui)?;

    ui.change_file(MOVED, FileChange::Rename(APPLICATION))?;
    let nested = Failure::at(&format!("{GATED}/"));
    nested.click(ui)?;
    // The rows past a page's depth continue on their own page.
    let more = project_node(&format!("{GATED}/more"));
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_label(ui, &more, "More modules…")
    })?;
    ui.expect_absent(&nested.retry)?;
    reveal_project_item(ui, &more)?;
    ui.double_click(&more)?;
    let outside = project_node(&format!("source-trees/{BINARY}/mod/outside:1"));
    expect_label(ui, &outside, "outside (inactive)")?;
    reveal_project_item(ui, &outside)?;
    ui.click(&outside)?;
    expect_label(ui, &format!("{outside}/leaf:1"), "leaf (inactive)")?;
    ui.checkpoint("nested-modules-after-retry")?;

    // Reopening the library reads its modules again too.
    toggle_target(ui, LIBRARY)?;
    let shapes = project_node(&format!("source-trees/{LIBRARY}/mod/shapes:1"));
    expect_label(ui, &shapes, "shapes")?;
    ui.expect_absent(&Failure::at(ROOT_FAILURE).retry)?;
    ui.checkpoint("modules-after-reopening")?;
    // Keeps no copy of the application among the evidence.
    ui.change_file(APPLICATION, FileChange::Remove)
}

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
