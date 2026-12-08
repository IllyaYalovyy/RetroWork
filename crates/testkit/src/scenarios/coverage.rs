//! Native coverage checks using the Cargo test fixture and the editor.

use super::*;

/// Measures scope and checks the coverage controls through native input.
pub const TEST_COVERAGE: &str = "cargo-test-coverage";
/// Drops the Run menu click that would start coverage.
pub const DROPPED_COVERAGE: &str = "dropped-test-with-coverage";

const ITEM: &str = "menu.run.cargo.coverage";
const TAB: &str = "dock.bottom.tab.projects.coverage";
const SUMMARY: &str = "view.projects.coverage.summary";
const ROW: &str = "view.projects.coverage.row.";
const METRICS: &str = "fixtures/coverage/metrics";

/// Opens the menu with a ready project.
pub fn prepare_coverage(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_present(&project_node("unit:metrics"))?;
    ui.click("menu.run")?;
    ui.visible(ITEM).map(drop)
}

/// Starts coverage and checks that the pointer was delivered to the intended command.
pub fn choose_coverage(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(ITEM)?;
    ui.expect_trace(
        mark,
        &[("ui.activate", ITEM), ("task.started", "llvm-cov test")],
    )
}

fn start(ui: &mut Ui<'_>, selector: &str) -> Outcome<u64> {
    prepare_coverage(ui)?;
    let mark = ui.trace_mark()?;
    choose_coverage(ui)?;
    ui.expect_trace(mark, &[("task.started", selector)])?;
    Ok(mark)
}

fn published(ui: &mut Ui<'_>, mark: u64, scope: &str) -> Outcome {
    ui.expect_trace(
        mark,
        &[("coverage.published", ""), ("task.finished", "succeeded")],
    )?;
    ui.expect_selected(TAB, true)?;
    ui.expect_text_contains(SUMMARY, scope)?;
    ui.expect_text_contains(SUMMARY, "UTC")?;
    ui.expect_text_contains(SUMMARY, "Last completed")?;
    ui.expect_text_contains(SUMMARY, "No mark: not measured")
}

fn library_row(ui: &mut Ui<'_>) -> Outcome<String> {
    let find = |snapshot: &UiSnapshot| {
        snapshot.with_prefix(ROW).into_iter().find_map(|row| {
            row.value
                .as_deref()?
                .starts_with("metrics/src/lib.rs\t")
                .then(|| row.id.clone())
        })
    };
    let snapshot = ui.wait_for("a coverage row for metrics/src/lib.rs", |snapshot| {
        find(snapshot).is_some()
    })?;
    find(&snapshot).ok_or_else(|| "Coverage library row disappeared".into())
}

fn expect_marks(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_text_contains("doc.gutter.3", "· covered · Covered")?;
    ui.expect_text_contains("doc.gutter.7", "· uncovered · Uncovered")?;
    ui.expect_text_contains("doc.gutter.11", "· uncovered · Uncovered")?;
    let snapshot = ui.wait_for("source with the coverage gutter", |_| true)?;
    let line = snapshot
        .find("doc.gutter.1")
        .and_then(|node| node.value.as_deref());
    if line.is_some_and(|value| value.contains("uncovered")) {
        return Err("The uninstrumented comment was labelled uncovered".into());
    }
    Ok(())
}

fn expect_no_marks(ui: &mut Ui<'_>) -> Outcome {
    ui.wait_for("the source without coverage marks", |snapshot| {
        snapshot.with_prefix("doc.gutter.").into_iter().all(|row| {
            row.value.as_deref().is_none_or(|value| {
                !value.contains("· covered ·") && !value.contains("· uncovered ·")
            })
        })
    })
    .map(drop)
}

pub(super) fn run(ui: &mut Ui<'_>) -> Outcome {
    ui.allowing(Duration::from_secs(45), exercise)
}

fn exercise(ui: &mut Ui<'_>) -> Outcome {
    let mark = start(ui, "--workspace")?;
    published(ui, mark, "Workspace coverage-fixture")?;
    let row = library_row(ui)?;
    ui.expect_text_contains(&row, "33.3%\t3 / 9")?;
    ui.click(&row)?;
    ui.expect_text_contains("doc.source", "A comment outside the measured functions")?;
    expect_marks(ui)?;
    ui.checkpoint("coverage-summary-and-gutter")?;

    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.click("menu.run")?;
    ui.click("menu.run.next-uncovered-line")?;
    ui.expect_text_contains("doc.position", "Ln 6, Col 1")?;
    ui.press("alt-shift-f8")?;
    ui.expect_text_contains("doc.position", "Ln 7, Col 1")?;
    ui.click("menu.run")?;
    ui.click("menu.run.previous-uncovered-line")?;
    ui.expect_text_contains("doc.position", "Ln 6, Col 1")?;
    ui.press("alt-shift-f7")?;
    ui.expect_text_contains("doc.position", "Ln 12, Col 1")?;
    ui.checkpoint("uncovered-navigation")?;

    ui.press("home")?;
    ui.type_text(" ")?;
    ui.expect_text_contains(&row, "Stale")?;
    expect_no_marks(ui)?;
    ui.press("ctrl-z")?;
    ui.expect_text_contains(&row, "Stale")?;
    ui.checkpoint("edited-file-stale")?;

    ui.click(PROJECTS_TAB)?;
    let package = project_node("unit:metrics");
    ui.click(&package)?;
    ui.expect_selected(&package, true)?;
    let mark = start(ui, "-p metrics")?;
    published(ui, mark, "Package metrics")?;
    let row = library_row(ui)?;
    ui.click(&row)?;
    expect_marks(ui)?;

    pick(
        ui,
        RUN_SELECTOR,
        "Coverage integration",
        "Coverage integration",
    )?;
    ui.change_file(&format!("{METRICS}/hold"), FileChange::Write("hold"))?;
    let mark = start(ui, "-p metrics --test exercise")?;
    ui.wait_for_up_to(
        Duration::from_secs(45),
        "the configured test to reach its pause",
        |snapshot| {
            snapshot
                .with_prefix(OUTPUT_LINE)
                .iter()
                .any(|line| line.label.contains("coverage fixture waiting"))
        },
    )?;
    ui.click("menu.run")?;
    ui.click("menu.run.stop")?;
    ui.expect_trace(
        mark,
        &[
            ("task.cancel", "Test with Coverage"),
            ("task.finished", "cancelled"),
        ],
    )?;
    ui.expect_no_trace(mark, "coverage.published")?;
    ui.click(TAB)?;
    ui.expect_text_contains(SUMMARY, "Package metrics")?;
    ui.checkpoint("cancel-keeps-last-report")?;

    ui.change_file(&format!("{METRICS}/hold"), FileChange::Remove)?;
    ui.change_file(&format!("{METRICS}/fail"), FileChange::Write("fail"))?;
    let mark = start(ui, "--test exercise")?;
    ui.expect_trace(mark, &[("task.finished", "failed")])?;
    ui.expect_no_trace(mark, "coverage.published")?;
    ui.click(TAB)?;
    ui.expect_text_contains(SUMMARY, "Package metrics")?;

    ui.change_file(&format!("{METRICS}/fail"), FileChange::Remove)?;
    let mark = start(ui, "--test exercise")?;
    published(ui, mark, "Run configuration Coverage integration")?;
    ui.expect_text_contains(SUMMARY, "no default features, metrics/extended")?;
    ui.checkpoint("run-configuration-retry")?;

    ui.click("menu.run")?;
    ui.click("menu.run.clear-coverage")?;
    ui.expect_text_contains("status.message", "Coverage cleared")?;
    ui.expect_absent(SUMMARY)?;
    expect_no_marks(ui)?;
    ui.checkpoint("coverage-cleared")
}
