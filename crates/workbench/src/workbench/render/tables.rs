//! How a table fits the width it is given.
//!
//! One column of a table takes the space the others leave, and holds what the
//! table is about, such as a message. Where the others leave too little, as in a
//! side dock, each row stacks its cells instead, with that column on top.

use super::*;
use gpui::canvas;
use retrowork_platform::{RowKind, TableColumn, TableRow};

/// The least width of the column that takes the space the others leave, in a
/// table that shows its columns side by side.
const LEAST_REST: f32 = 200.;

/// Height of a line in a row of stacked cells.
const STACKED_LINE: f32 = 17.;
/// Lines the top cell may take before its end is left out.
const TOP_LINES: usize = 2;
/// Height of a row of stacked cells: the top cell and a line for the others.
pub(super) const STACKED_ROW_HEIGHT: f32 = STACKED_LINE * (TOP_LINES as f32 + 1.) + 5.;

/// The width of the column that takes the space the others leave in `width`, or
/// `None` when the rows should stack their cells. A table whose columns all have
/// a width of their own never does.
pub(super) fn rest_width(columns: &[TableColumn], width: f32) -> Option<f32> {
    let others: f32 = columns.iter().filter_map(|column| column.width).sum();
    let rest = width - others;
    (rest >= LEAST_REST || columns.iter().all(|column| column.width.is_some())).then_some(rest)
}

/// Cuts what does not fit into a cell of `column`.
pub(super) fn cut<Cell: gpui::Styled>(cell: Cell, column: &TableColumn) -> Cell {
    let cell = cell.min_w_0().overflow_hidden().whitespace_nowrap();
    if column.keeps_end {
        cell.text_ellipsis_start()
    } else {
        cell.text_ellipsis()
    }
}

/// What `row` says in words: the meaning of its icon, then its cells.
pub(super) fn row_value(row: &TableRow) -> String {
    let severity = match row.kind {
        Some(RowKind::Problem(severity)) => Some(severity.label()),
        _ => None,
    };
    let cells = row.cells.iter().map(String::as_str);
    (severity.into_iter().chain(cells).collect::<Vec<_>>()).join("\t")
}

/// Sorts what belongs to each column into the one on top and the others.
fn top_and_others<'a>(
    columns: &'a [TableColumn],
    cells: impl Iterator<Item = &'a String>,
) -> (String, Vec<(&'a TableColumn, &'a str)>) {
    let (top, others): (Vec<_>, Vec<_>) = (columns.iter().zip(cells))
        .map(|(column, cell)| (column, cell.as_str()))
        .filter(|(_, cell)| !cell.is_empty())
        .partition(|(column, _)| column.width.is_none());
    let top: Vec<_> = top.into_iter().map(|(_, cell)| cell).collect();
    (top.join(" · "), others)
}

/// Names the columns in the order in which a row stacks their cells.
pub(super) fn stacked_title(columns: &[TableColumn]) -> String {
    let (top, others) = top_and_others(columns, columns.iter().map(|column| &column.title));
    let others = others.into_iter().map(|(_, title)| title);
    (std::iter::once(top.as_str()).chain(others))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The cells of `row` one above the other, with the top cell observed as `id`.
/// What does not fit is in a tooltip that names every cell.
pub(super) fn stacked_row(
    columns: &[TableColumn],
    row: &TableRow,
    id: String,
    frame: &SharedFrame,
) -> Stateful<Div> {
    let (top, others) = top_and_others(columns, row.cells.iter());
    // The longest cell gives way, so that short ones stay whole beside it.
    let longest = others.iter().map(|(_, cell)| cell.len()).max();
    let others = others.into_iter().map(|(column, cell)| {
        let cell_line = div().child(cell.to_owned());
        if Some(cell.len()) == longest {
            cut(cell_line, column)
        } else {
            cell_line.flex_none()
        }
    });
    let whole: Vec<String> = (columns.iter().zip(&row.cells))
        .filter(|(_, cell)| !cell.is_empty())
        .map(|(column, cell)| format!("{}: {cell}", column.title))
        .collect();
    div()
        .id(eid(id.clone()))
        .size_full()
        .flex()
        .items_center()
        .gap_2()
        .overflow_hidden()
        .line_height(px(STACKED_LINE))
        .children(row.kind.map(crate::views::row_icon))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .relative()
                        .whitespace_normal()
                        .line_clamp(TOP_LINES)
                        .text_ellipsis()
                        .child(top.clone())
                        .child(Probe::new(id, Role::Text, top).element(frame)),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .opacity(0.75)
                        .text_color(theme::tone(row.tone))
                        .children(others),
                ),
        )
        .tooltip(move |window, cx| {
            let lines = whole.clone();
            Tooltip::element(move |_, _| {
                div()
                    .max_w(px(480.))
                    .whitespace_normal()
                    .children(lines.clone())
            })
            .build(window, cx)
        })
}

impl Workbench {
    /// Fills the space it is given with what `draw` makes for its width, given as
    /// it would be at a scale of 100%.
    pub(super) fn fill_width(
        &self,
        cx: &Context<Self>,
        draw: impl FnOnce(&mut Self, f32, &mut Window, &mut Context<Self>) -> AnyElement + 'static,
    ) -> AnyElement {
        let owner = cx.weak_entity();
        canvas(
            move |bounds, window, cx| {
                let width = unscaled(bounds.size.width);
                let mut content = owner
                    .update(cx, |this, cx| draw(this, width, window, cx))
                    .ok()?;
                content.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx);
                Some(content)
            },
            |_, content, window, cx| {
                if let Some(mut content) = content {
                    content.paint(window, cx);
                }
            },
        )
        .size_full()
        .into_any_element()
    }
}
