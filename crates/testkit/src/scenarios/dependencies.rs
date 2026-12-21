//! Native traversal of a locked Cargo workspace and a writable Git dependency.

use super::*;

/// The native workspace and dependency source workflow.
pub const CARGO_DEPENDENCIES: &str = "cargo-dependency-browser";
/// Drops the click that should expand the package's Dependencies row.
pub const DROPPED_DEPENDENCIES: &str = "dropped-dependency-expansion";

const DEPENDENCIES: &str = "package:workspace-app/dependencies";
/// The row of the Git dependency whose source a definition opens.
const DEFINITION: &str = "package:support/dependencies/0";

/// Opens the prepared workspace before operating its tree.
pub fn open_dependencies(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_present(&project_node("unit:workspace-app"))?;
    reveal_project_item(ui, &project_node(DEPENDENCIES))
}

/// Expands a package's immediate dependency list with the pointer.
pub fn expand_dependencies(ui: &mut Ui<'_>) -> Outcome {
    let node = project_node(DEPENDENCIES);
    ui.expect_text(&node, "collapsed")?;
    let mark = ui.trace_mark()?;
    ui.click(&node)?;
    ui.expect_trace(
        mark,
        &[("project.dependency-toggled", &format!("p1/{DEPENDENCIES}"))],
    )?;
    ui.expect_text(&node, "expanded")
}

fn package_node(ui: &mut Ui<'_>, id: &str, label: &str) -> Outcome {
    ui.wait_for(&format!("a {label} package row"), |snapshot| {
        snapshot
            .find(&project_node(id))
            .is_some_and(|node| node.label.contains(label))
    })
    .map(drop)
}

fn selected_source(snapshot: &UiSnapshot, scope: &str, suffix: &str) -> bool {
    snapshot
        .with_prefix("doc.tab.projects.source:")
        .into_iter()
        .any(|tab| tab.selected && tab.id.contains(scope) && tab.id.ends_with(suffix))
}

/// Browses dependencies, requests analysis from their source and checks writes are refused.
pub fn browse_dependencies(ui: &mut Ui<'_>) -> Outcome {
    open_dependencies(ui)?;
    let left = ui.visible("dock.left")?;
    let (x, y) = left_divider(&left.bounds);
    ui.drag((x, y), (x + 220., y))?;
    reload_dependencies(ui)?;
    page_dependencies(ui)?;
    browse_dependency_tree(ui)?;
    follow_dependency_definitions(ui)?;
    inspect_dependency(ui)?;
    search_dependency_sources(ui)
}

fn reload_dependencies(ui: &mut Ui<'_>) -> Outcome {
    reach_dock_tab(ui, "bottom", HEALTH_TAB)?;
    let warning = health_entry(ui, "Dependencies", "offline")?;
    let action = format!("{warning}/action");
    expect_label(ui, &action, "↻ Reload Project")?;
    ui.checkpoint("dependencies-offline-warning")?;
    // The cache is outside the workspace, so restoring it does not trigger a reload.
    ui.change_file(
        "dependency-cache/git",
        FileChange::Rename("dependency-cache/failed-git"),
    )?;
    ui.change_file(
        "dependency-cache/pending-git",
        FileChange::Rename("dependency-cache/git"),
    )?;
    let mark = ui.trace_mark()?;
    ui.double_click(&action)?;
    ui.expect_trace(
        mark,
        &[
            ("project.reload_started", "1"),
            ("project.refreshed", "dependencies"),
        ],
    )?;
    ui.expect_absent(&warning)?;
    ui.checkpoint("dependencies-reloaded")
}

fn page_dependencies(ui: &mut Ui<'_>) -> Outcome {
    let branch = "package:nondefault/dependencies";
    let folder = project_node(branch);
    reveal_project_item(ui, &folder)?;
    ui.click(&folder)?;
    let more = project_node(&format!("{branch}/page:32"));
    reveal_project_item(ui, &more)?;
    ui.double_click(&more)?;
    package_node(ui, &format!("{branch}/32"), "wide-32")?;
    ui.checkpoint("dependency-continuation")?;
    let previous = project_node(&format!("{branch}/page:0"));
    reveal_project_item(ui, &previous)?;
    ui.double_click(&previous)?;
    package_node(ui, &format!("{branch}/0"), "wide-00")?;
    let back = project_node(&format!("{branch}/back"));
    reveal_project_item(ui, &back)?;
    ui.double_click(&back)?;
    reveal_project_item(ui, &folder)?;
    ui.click(&folder)?;
    Ok(())
}

fn browse_dependency_tree(ui: &mut Ui<'_>) -> Outcome {
    package_node(ui, "unit:workspace-app", "default member")?;
    package_node(ui, "unit:support", "workspace member")?;
    for (id, label) in [
        ("package:workspace-app/bin", "Binaries"),
        ("target:support:lib:support", "lib support"),
        ("target:workspace-app:bin:alternate", "bin alternate"),
        ("target:workspace-app:test:workspace", "test workspace"),
        ("target:workspace-app:example:greeting", "example greeting"),
        ("target:workspace-app:bench:speed", "bench speed"),
        (
            "target:workspace-app:build script:build-script-build",
            "build script",
        ),
    ] {
        package_node(ui, id, label)?;
    }
    let group = project_node("package:workspace-app/bin");
    reveal_project_item(ui, &group)?;
    ui.click(&group)?;
    ui.expect_text(&group, "collapsed")?;
    ui.expect_absent(&project_node("target:workspace-app:bin:alternate"))?;
    ui.click(&group)?;
    ui.expect_text(&group, "expanded")?;
    expand_dependencies(ui)?;
    for (index, kind) in ["build", "dev", "normal"].into_iter().enumerate() {
        package_node(
            ui,
            &format!("{DEPENDENCIES}/{index}"),
            &format!("0.1.0 · {kind} · path"),
        )?;
    }
    let normal = format!("{DEPENDENCIES}/2");
    let vendor = format!("{normal}/0");
    ui.expect_absent(&project_node(&vendor))?;
    reveal_project_item(ui, &project_node(&normal))?;
    ui.click(&project_node(&normal))?;
    let source = project_node(&format!("{normal}/source"));
    package_node(ui, &format!("{normal}/source"), "Open Source")?;
    reveal_project_item(ui, &source)?;
    ui.double_click(&source)?;
    ui.wait_for("the member's library source", |snapshot| {
        selected_source(snapshot, "/fixtures/dependencies/", "/support/src/lib.rs")
    })?;
    let (member, _) = selected_document(ui, "projects.source")?;
    ui.click(&format!("{member}.close"))?;
    package_node(ui, &vendor, "vendor 0.1.0 · normal · Git")?;
    package_node(ui, &vendor, "features: default, messages")?;
    reveal_project_item(ui, &project_node(&vendor))?;
    ui.checkpoint("transitive-git-dependency")?;
    ui.double_click(&project_node(&vendor))?;
    ui.expect_text_contains("doc.position", "Read-only")?;
    let (tab, _) = selected_document(ui, "projects.source")?;
    let checkout = tab
        .strip_prefix("doc.tab.projects.source:")
        .ok_or("No checkout tab")?;
    if !checkout.contains("/git/checkouts/") {
        return Err(format!(
            "Expected an actual Cargo Git checkout, found {checkout}"
        ));
    }
    ui.click(&format!("{tab}.close"))?;
    reveal_project_item(ui, &project_node(DEPENDENCIES))?;
    ui.click(&project_node(DEPENDENCIES))
}

fn follow_dependency_definitions(ui: &mut Ui<'_>) -> Outcome {
    let target = project_node("target:workspace-app:bin:workspace-app");
    reveal_project_item(ui, &target)?;
    let row = ui
        .visible(&target)?
        .visible
        .expect("visible project target");
    ui.scroll_at(row.center(), 0)?;
    ui.double_click(&target)?;
    ui.wait_for("the workspace application source", |snapshot| {
        selected_source(snapshot, "/fixtures/dependencies/", "/app/src/main.rs")
    })?;
    reach_dock_tab(ui, "bottom", LANGUAGE_SERVERS_TAB)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer_at(ui, "/fixtures/dependencies", "Ready", "1", "0")
    })?;
    place_cursor(ui, 1, 42)?;
    until_answered(
        ui,
        |ui| ui.press("f12"),
        |snapshot| selected_source(snapshot, "/fixtures/dependencies/", "/support/src/lib.rs"),
    )?;
    place_cursor(ui, 1, 45)?;
    until_answered(
        ui,
        |ui| choose(ui, "go", "definition"),
        |snapshot| selected_source(snapshot, "/git/checkouts/", "/package/src/lib.rs"),
    )?;
    ui.expect_text_contains("doc.position", "Read-only")?;
    follow::expect_current(ui, &project_node(""), Some(DEFINITION))?;
    ui.checkpoint("dependency-definition")?;
    place_cursor(ui, 4, 17)?;
    until_answered(
        ui,
        |ui| ui.press("f12"),
        |snapshot| selected_source(snapshot, "/git/checkouts/", "/package/src/detail.rs"),
    )?;
    ui.expect_text_contains("doc.position", "Read-only file · Ln 2, Col 8")?;
    reach_dock_tab(ui, "bottom", LANGUAGE_SERVERS_TAB)?;
    expect_rust_analyzer_at(ui, "/fixtures/dependencies", "Ready", "4", "0")?;
    ui.checkpoint("definition-within-checkout")
}

fn inspect_dependency(ui: &mut Ui<'_>) -> Outcome {
    let docs = Control::new("ctrl-alt-d", "documentation", "documentation");
    assist_until(ui, &docs, false, |snapshot| {
        assistance(snapshot)
            .iter()
            .any(|line| line.contains("The message shared with the workspace"))
    })?;
    ui.expect_absent(ASSISTANCE_INPUT)?;
    ui.checkpoint("checkout-documentation")?;
    until_answered(
        ui,
        |ui| ui.press("shift-f12"),
        |snapshot| {
            has_row(snapshot, NAVIGATION_ROW, |row| {
                row.starts_with("message_text\treference\t")
                    && row.contains("support/src/lib.rs:3:")
            })
        },
    )?;
    ui.checkpoint("checkout-references")?;

    let (detail, _) = selected_document(ui, "projects.source")?;
    let file = detail
        .strip_prefix("doc.tab.projects.source:")
        .ok_or("No detail source tab")?;
    std::fs::OpenOptions::new()
        .write(true)
        .open(file)
        .map_err(|error| format!("The test requires a writable checkout: {error}"))?;
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.type_text("blocked edit")?;
    ui.expect_text("doc.source", "/// The message shared with the workspace.")?;
    ui.press("ctrl-s")?;
    ui.click("menu.file")?;
    for id in ["menu.file.save", "menu.file.save-as"] {
        require_disabled(ui, id)?;
    }
    ui.press("escape")?;
    ui.click("menu.code")?;
    for id in [
        "menu.code.rename",
        "menu.code.code-actions",
        "menu.code.format-document",
    ] {
        require_disabled(ui, id)?;
    }
    ui.press("escape")?;
    ui.click("doc.source")?;
    ui.press("f2")?;
    ui.expect_absent(ASSISTANCE_INPUT)?;
    ui.expect_file(
        file,
        include_str!("../../../../fixtures/projects/dependencies/vendor/src/detail.rs"),
    )?;
    ui.checkpoint("checkout-read-only")
}

fn search_dependency_sources(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-p")?;
    find_files(ui, "detail.rs", 0)?;
    ui.checkpoint("checkout-excluded-from-finder")?;
    tools_item(ui, "include-dependency-sources")?;
    ui.expect_text_contains("doc.summary", "dependencies included")?;
    find_files(ui, "detail.rs", 1)?;
    ui.expect_text_contains("doc.row.0", "(dependency)")?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.position", "Read-only")?;
    ui.checkpoint("checkout-included-on-request")?;
    ui.press("ctrl-p")?;
    find_files(ui, "checkout-note.rs", 1)?;
    ui.press("enter")?;
    ui.wait_for("a source outside the Git package", |snapshot| {
        selected_source(snapshot, "/git/checkouts/", "/shared/checkout-note.rs")
    })?;
    ui.expect_text_contains("doc.position", "Read-only")?;
    reach_dock_tab(ui, "bottom", LANGUAGE_SERVERS_TAB)?;
    expect_rust_analyzer_at(ui, "/fixtures/dependencies", "Ready", "5", "0")?;
    ui.checkpoint("shared-checkout-source")?;
    ui.press("ctrl-p")?;
    tools_item(ui, "include-dependency-sources")?;
    find_files(ui, "detail.rs", 0)
}

fn require_disabled(ui: &mut Ui<'_>, id: &str) -> Outcome {
    ui.wait_for(&format!("{id} to be disabled"), |snapshot| {
        snapshot
            .find(id)
            .is_some_and(|node| node.disabled_reason.is_some())
    })
    .map(drop)
}
