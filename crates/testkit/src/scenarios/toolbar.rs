//! Build and Run beside the selectors they use, in each toolbar style, for
//! two projects whose binaries both have a `src/main.rs`.

use super::follow::expect_current;
use super::*;

/// Runs the selected target while the other project's file is open, marks a
/// target that cannot run, and draws the toolbar in each style.
pub const TOOLBAR_TARGETS: &str = "toolbar-build-and-run-targets";
/// Lands the click on Run on the Run Configuration selector to its left.
pub const MISAIMED_TOOLBAR_RUN: &str = "misaimed-pointer-running-from-toolbar";

/// The two projects, each with its own `src/main.rs`.
pub const TOOLBAR_PROJECTS: [&str; 2] = ["fixtures/toolbar-alpha", "fixtures/toolbar-beta"];

const BUILD: &str = "toolbar.projects.build";
const RUN: &str = "toolbar.projects.run";
const TOOLBAR_MENU: &str = "menu.view.toolbar";
const TREE: &str = "view.projects.tree.node.";
const ALPHA_BIN: &str = "view.projects.tree.node.p1/target:toolbar-alpha:bin:toolbar-alpha";
const BETA_BIN: &str = "view.projects.tree.node.p2/target:toolbar-beta:bin:toolbar-beta";
const BETA_LIB: &str = "view.projects.tree.node.p2/target:toolbar-beta:lib:toolbar_beta";
const ALPHA_TARGET: &str = "bin toolbar-alpha (toolbar-alpha)";
const BETA_LIBRARY: &str = "lib toolbar_beta (toolbar-beta)";
/// The Run Configuration choice that runs what Projects selects.
const ALPHA_SELECTION: &str = "Selection: bin toolbar-alpha (toolbar-alpha)";
const BETA_SELECTION: &str = "Selection: lib toolbar_beta (toolbar-beta)";
const CANNOT_RUN: &str = "lib toolbar_beta cannot be run; select a binary or an example";
const SOURCE_TABS: &str = "doc.tab.projects.source:";
/// The farthest a selector's action may be drawn from it. A caption below a
/// short choice can be wider than the choice.
const BESIDE: f32 = 40.;

/// Runs [`TOOLBAR_TARGETS`] in a wide window, leaving Text Below Icons chosen.
pub fn toolbar_targets(ui: &mut Ui<'_>) -> Outcome {
    ui.visible(ALPHA_BIN)?;
    expect_toolbar(ui, "icons")?;
    prepare_toolbar_run(ui)?;
    run_from_toolbar(ui)?;
    mark_unavailable_target(ui)?;

    choose_toolbar_style(ui, "icons", "text")?;
    expect_toolbar(ui, "text")?;
    build_release_by_keyboard(ui)?;
    ui.checkpoint("text-only")?;

    choose_toolbar_style(ui, "text", "text-below-icons")?;
    expect_toolbar(ui, "text-below-icons")?;
    ui.checkpoint("text-below-icons")
}

/// Opens both `main.rs` files, selects the first project's binary and shows
/// the second project's file, so that the editor and the run target differ.
pub fn prepare_toolbar_run(ui: &mut Ui<'_>) -> Outcome {
    for (target, file) in [
        (BETA_BIN, "toolbar-beta/src/main.rs"),
        (ALPHA_BIN, "toolbar-alpha/src/main.rs"),
    ] {
        reveal_project_item(ui, target)?;
        ui.double_click(target)?;
        expect_selected_tab(ui, file)?;
    }
    expect_main_tabs(ui)?;
    ui.expect_text(RUN_SELECTOR, ALPHA_SELECTION)?;
    ui.expect_text(RUN, &format!("Run {ALPHA_TARGET} with Debug"))?;
    ui.expect_text(BUILD, &format!("Build {ALPHA_TARGET} with Debug"))?;

    let beta = main_tab(ui, "toolbar-beta")?;
    ui.click(&beta)?;
    expect_selected_tab(ui, "toolbar-beta/src/main.rs")?;
    // Following the file moves the tree's highlight but not the run target.
    expect_current(ui, TREE, Some("p2/target:toolbar-beta:bin:toolbar-beta"))?;
    ui.expect_text(RUN_SELECTOR, ALPHA_SELECTION)?;
    ui.checkpoint("editor-differs-from-run-target")?;

    ui.expect_tooltip(RUN, &format!("Run {ALPHA_TARGET} with Debug (F6)"))?;
    ui.checkpoint("run-tooltip")
}

/// Clicks Run and checks that the selected target ran, not the open file's.
pub fn run_from_toolbar(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(RUN)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", RUN),
            ("task.started", "--bin toolbar-alpha"),
            ("task.finished", "Run bin toolbar-alpha: succeeded"),
        ],
    )?;
    expect_build_line(ui, "toolbar-alpha ran")?;
    expect_selected_tab(ui, "toolbar-beta/src/main.rs")?;
    ui.checkpoint("ran-run-target")
}

/// Selects a library, which Run cannot start, and checks that the selector,
/// its tooltip, its menu and Run say so.
fn mark_unavailable_target(ui: &mut Ui<'_>) -> Outcome {
    reveal_project_item(ui, BETA_LIB)?;
    ui.click(BETA_LIB)?;
    ui.expect_text(RUN_SELECTOR, BETA_SELECTION)?;
    ui.expect_text(&format!("{RUN_SELECTOR}.unavailable"), CANNOT_RUN)?;
    ui.wait_for("Run to be disabled for the library", |snapshot| {
        (snapshot.find(RUN)).is_some_and(|run| run.disabled_reason.as_deref() == Some(CANNOT_RUN))
    })?;
    ui.expect_tooltip(
        RUN_SELECTOR,
        &format!("Run Configuration: {BETA_SELECTION}\n{CANNOT_RUN}"),
    )?;
    ui.checkpoint("unavailable-target")?;

    ui.click(RUN_SELECTOR)?;
    let item = format!("{RUN_SELECTOR}.selected-target");
    ui.wait_for(
        "the library marked in the Run Configuration menu",
        |snapshot| {
            (snapshot.find(&item)).is_some_and(|row| {
                row.selected
                    && row.label == BETA_SELECTION
                    && row.value.as_deref() == Some(CANNOT_RUN)
            })
        },
    )?;
    ui.checkpoint("unavailable-in-menu")?;
    ui.press("escape")?;
    ui.expect_absent(&item)
}

/// Picks Release in the Build Configuration menu with the arrow keys and
/// builds the selected library with F11.
fn build_release_by_keyboard(ui: &mut Ui<'_>) -> Outcome {
    ui.click(BUILD_SELECTOR)?;
    ui.expect_present(&format!("{BUILD_SELECTOR}.Release"))?;
    ui.press_repeatedly("down", 2)?;
    let mark = ui.trace_mark()?;
    ui.press("enter")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", BUILD_SELECTOR),
            ("configuration.selected", "Release"),
        ],
    )?;
    ui.expect_text(BUILD_SELECTOR, "Release")?;
    ui.expect_text(BUILD, &format!("Build {BETA_LIBRARY} with Release"))?;
    let mark = ui.trace_mark()?;
    ui.press("f11")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "f11"),
            ("task.started", "--release"),
            ("task.finished", "Build lib toolbar_beta: succeeded"),
        ],
    )?;
    ui.expect_trace(mark, &[("task.started", "-p toolbar-beta --lib")])
}

/// Checks the style a restart kept and draws every style in a narrow window.
pub fn toolbar_at_narrow_width(ui: &mut Ui<'_>) -> Outcome {
    expect_main_tabs(ui)?;
    expect_toolbar(ui, "text-below-icons")?;
    ui.checkpoint("narrow-text-below-icons")?;
    choose_toolbar_style(ui, "text-below-icons", "text")?;
    expect_toolbar(ui, "text")?;
    ui.checkpoint("narrow-text-only")?;
    choose_toolbar_style(ui, "text", "icons")?;
    expect_toolbar(ui, "icons")?;
    ui.checkpoint("narrow-icons")
}

/// Chooses View > Toolbar > `style` with the pointer, after checking that the
/// menu marks `current` as chosen.
fn choose_toolbar_style(ui: &mut Ui<'_>, current: &str, style: &str) -> Outcome {
    ui.click("menu.view")?;
    ui.click(TOOLBAR_MENU)?;
    ui.expect_selected(&format!("{TOOLBAR_MENU}.{current}"), true)?;
    let item = format!("{TOOLBAR_MENU}.{style}");
    let mark = ui.trace_mark()?;
    ui.click(&item)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", TOOLBAR_MENU),
            ("toolbar.style", style),
            ("command.executed", "workbench.toolbar"),
        ],
    )?;
    ui.expect_absent(&item)
}

/// The element id of the `main.rs` tab of `project`.
fn main_tab(ui: &mut Ui<'_>, project: &str) -> Outcome<String> {
    let file = format!("{project}/src/main.rs");
    let snapshot = ui.wait_for(&format!("the tab of `{file}`"), |snapshot| {
        (snapshot.with_prefix(SOURCE_TABS).iter()).any(|tab| tab.id.ends_with(&file))
    })?;
    let tab = (snapshot.with_prefix(SOURCE_TABS).into_iter()).find(|tab| tab.id.ends_with(&file));
    Ok(tab.expect("the condition found it").id.clone())
}

/// Waits until the selected source tab shows `file`.
fn expect_selected_tab(ui: &mut Ui<'_>, file: &str) -> Outcome {
    ui.wait_for(&format!("`{file}` to be the selected source"), |snapshot| {
        (snapshot.with_prefix(SOURCE_TABS).iter()).any(|tab| tab.selected && tab.id.ends_with(file))
    })
    .map(drop)
}

/// Waits until the two `main.rs` tabs name the folders that tell them apart.
fn expect_main_tabs(ui: &mut Ui<'_>) -> Outcome {
    ui.wait_for("both `main.rs` tabs to name their folders", |snapshot| {
        let tabs = snapshot.with_prefix(SOURCE_TABS);
        ["toolbar-alpha", "toolbar-beta"].iter().all(|project| {
            tabs.iter().any(|tab| {
                tab.id.ends_with(&format!("{project}/src/main.rs"))
                    && tab.label == "main.rs"
                    && tab.value.as_deref() == Some(&format!("{project}/src"))
            })
        })
    })
    .map(drop)
}

/// Waits until the toolbar is drawn in `style` (`icons`, `text-below-icons`
/// or `text`) and fits the window: every control is shown in full, above the
/// docks and apart from the others, and Build and Run follow their selectors
/// on the same line.
fn expect_toolbar(ui: &mut Ui<'_>, style: &str) -> Outcome {
    let drawn = ui.wait_for(&format!("the toolbar in the `{style}` style"), |snapshot| {
        toolbar_problem(snapshot, style).is_none()
    });
    match drawn {
        Ok(_) => Ok(()),
        Err(error) => {
            let snapshot = ui.wait_for("the toolbar", |_| true)?;
            let problem = toolbar_problem(&snapshot, style).unwrap_or_default();
            Err(format!("the toolbar is wrong: {problem}\n{error}"))
        }
    }
}

/// What is wrong with the toolbar of `snapshot` for `style`, if anything.
fn toolbar_problem(snapshot: &UiSnapshot, style: &str) -> Option<String> {
    let controls: Vec<_> = (snapshot.with_prefix("toolbar.").into_iter())
        .filter(|node| !node.id.ends_with(".tooltip") && !node.id.ends_with(".unavailable"))
        .collect();
    let find = |id: &str| controls.iter().copied().find(|node| node.id == id);
    let (Some(build_selector), Some(build), Some(run_selector), Some(run)) = (
        find(BUILD_SELECTOR),
        find(BUILD),
        find(RUN_SELECTOR),
        find(RUN),
    ) else {
        return Some("Build, Run or a selector is missing".into());
    };
    let docks = snapshot.find("dock.left")?.bounds.y;
    for node in &controls {
        let bounds = node.bounds;
        if node.visible != Some(bounds) {
            return Some(format!("`{}` is cut off", node.id));
        }
        if bounds.x < 0. || bounds.x + bounds.width > snapshot.width + 0.5 {
            return Some(format!("`{}` is outside the window", node.id));
        }
        if bounds.y + bounds.height > docks + 0.5 {
            return Some(format!("`{}` reaches into the docks", node.id));
        }
    }
    for (index, first) in controls.iter().enumerate() {
        if let Some(second) = (controls[index + 1..].iter()).find(|second| overlap(first, second)) {
            return Some(format!("`{}` overlaps `{}`", first.id, second.id));
        }
    }
    for (selector, action) in [(build_selector, build), (run_selector, run)] {
        let gap = action.bounds.x - (selector.bounds.x + selector.bounds.width);
        let same_line = action.bounds.y < selector.bounds.y + selector.bounds.height
            && selector.bounds.y < action.bounds.y + action.bounds.height;
        if !(-0.5..=BESIDE).contains(&gap) || !same_line {
            return Some(format!(
                "`{}` is not right after `{}`",
                action.id, selector.id
            ));
        }
    }
    // Buttons are 24 px high, and an icon alone makes them square. The
    // controls are measured inside their 1 px border.
    let size = (build.bounds.width, build.bounds.height);
    let styled = match style {
        "icons" => [build, run].iter().all(|button| {
            (button.bounds.width - 22.).abs() <= 1. && (button.bounds.height - 22.).abs() <= 1.
        }),
        "text-below-icons" => size.1 >= 28.,
        _ => (size.1 - 22.).abs() <= 1. && size.0 > 32.,
    };
    (!styled).then(|| format!("Build is {size:?}, not drawn in the `{style}` style"))
}

/// Whether two controls cover a common area.
fn overlap(first: &UiNode, second: &UiNode) -> bool {
    let (a, b) = (first.bounds, second.bounds);
    a.x + 0.5 < b.x + b.width
        && b.x + 0.5 < a.x + a.width
        && a.y + 0.5 < b.y + b.height
        && b.y + 0.5 < a.y + a.height
}
