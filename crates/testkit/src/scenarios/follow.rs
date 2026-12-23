//! Checks which row a navigation tree marks as the current file.

use super::*;

/// Waits until the row of `tree` whose id ends with `row` is its only
/// selected one and is drawn in full, or until no row is selected.
pub(super) fn expect_current(ui: &mut Ui<'_>, tree: &str, row: Option<&str>) -> Outcome {
    let what = format!("`{tree}` to show {row:?} as the current row");
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.wait_for(&what, |snapshot| {
            let rows = snapshot.with_prefix(tree);
            let current: Vec<_> = rows.iter().filter(|node| node.selected).collect();
            match (current.as_slice(), row) {
                ([], None) => !rows.is_empty(),
                ([node], Some(row)) => {
                    node.id.ends_with(row)
                        && (node.visible)
                            .is_some_and(|seen| seen.height >= node.bounds.height - 0.5)
                }
                _ => false,
            }
        })
    })
    .map(drop)
}
