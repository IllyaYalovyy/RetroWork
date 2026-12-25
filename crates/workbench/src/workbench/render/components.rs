//! Adapts platform inspection models to the component library's collection widgets.

use super::{
    tables::{STACKED_ROW_HEIGHT, cut, rest_width, row_value, stacked_row, stacked_title},
    tree::TREE_ROW_HEIGHT,
    *,
};
use crate::views::row_icon;
use gpui::{
    KeyBinding,
    component::{
        Sizable as _,
        list::ListItem,
        table::{Column, DataTable, TableDelegate, TableEvent, TableState},
        tree::{TreeEvent, TreeItem, TreeState, tree},
    },
};
use std::cell::Cell;

/// Key context of the component library's tables.
const TABLE_CONTEXT: &str = "DataTable";

/// Opens the selected row of a component table, as a double click does.
#[derive(Clone, Debug, Default, PartialEq, Action)]
#[action(namespace = retrowork, no_json)]
struct OpenRow;

/// Binds Enter in component tables to [`OpenRow`].
pub(in crate::workbench) fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("enter", OpenRow, Some(TABLE_CONTEXT))]);
}

pub(in crate::workbench) struct ComponentTree {
    model: TreeModel,
    state: Entity<TreeState>,
    _events: Subscription,
}

pub(in crate::workbench) struct ComponentTable {
    state: Entity<TableState<Rows>>,
    synced_selections: Rc<Cell<usize>>,
    _events: Subscription,
}

impl Workbench {
    /// Returns the component table's focus handle when it owns keyboard input.
    pub(in crate::workbench) fn focused_component_table(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<FocusHandle> {
        self.component_tables.values().find_map(|table| {
            let focus = table.state.read(cx).focus_handle(cx);
            focus.is_focused(window).then_some(focus)
        })
    }

    pub(super) fn render_component_tree(
        &mut self,
        prefix: String,
        target: ViewTarget,
        model: TreeModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if model.roots.is_empty() {
            self.component_trees.remove(&prefix);
            return self.hint(&prefix, &model.empty_hint);
        }
        let entry = self
            .component_trees
            .entry(prefix.clone())
            .or_insert_with(|| {
                let state = cx.new(|cx| TreeState::new(cx));
                let events = cx.subscribe_in(
                    &state,
                    window,
                    move |this, _, event: &TreeEvent, window, cx| {
                        let (TreeEvent::Expanded(id) | TreeEvent::Collapsed(id)) = event;
                        this.view_event(&target, ViewEvent::TreeToggle(id.to_string()), window, cx);
                    },
                );
                ComponentTree {
                    state,
                    model: TreeModel::default(),
                    _events: events,
                }
            });
        if entry.model != model {
            entry.state.update(cx, |state, cx| {
                let selected = state.selected_item().map(|item| item.id.clone());
                state.set_items(model.roots.iter().map(tree_item).collect::<Vec<_>>(), cx);
                state.set_selected_index(selected.and_then(|id| state.index_of(&id)), cx);
            });
            entry.model = model;
        }
        let frame = self.frame.clone();
        tree(&entry.state, move |_, entry, selected, _, _| {
            let item = entry.item();
            let (state, marker) = match (entry.is_folder(), entry.is_expanded()) {
                (false, _) => ("leaf", None),
                (true, true) => ("expanded", Some(IconName::ChevronDown)),
                (true, false) => ("collapsed", Some(IconName::ChevronRight)),
            };
            let marker = marker.map(|icon| Icon::new(icon).size(px(14.)).text_color(text_muted()));
            let id = format!("{prefix}.node.{}", item.id);
            ListItem::new(eid(id.clone()))
                .accessibility_label(item.label.clone())
                .h(px(TREE_ROW_HEIGHT))
                .px_2()
                .py_0()
                .text_size(px(FONT_SIZE))
                .child(
                    div()
                        .relative()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_1()
                        .pl(px(16. * entry.depth() as f32))
                        .child(div().size(px(14.)).flex_none().children(marker))
                        .child(
                            div()
                                .id("value")
                                .truncate()
                                .child(item.label.clone())
                                .tooltip({
                                    let label = item.label.clone();
                                    move |window, cx| Tooltip::new(label.clone()).build(window, cx)
                                }),
                        )
                        .child(
                            Probe::new(id, Role::TreeItem, item.label.to_string())
                                .selected(selected)
                                .value(state)
                                .element(&frame),
                        ),
                )
        })
        .into_any_element()
    }

    pub(super) fn render_component_table(
        &mut self,
        prefix: String,
        target: ViewTarget,
        model: TableModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if model.rows.is_empty() {
            self.component_tables.remove(&prefix);
            return self.hint(&prefix, &model.summary);
        }
        let table = self
            .component_tables
            .entry(prefix.clone())
            .or_insert_with(|| {
                let delegate = Rows {
                    prefix: prefix.clone(),
                    frame: self.frame.clone(),
                    model: model.clone(),
                    width: 0.,
                };
                let state = cx.new(|cx| TableState::new(delegate, window, cx).sortable(false));
                let synced_selections = Rc::new(Cell::new(0_usize));
                let pending = synced_selections.clone();
                let target = target.clone();
                let events = cx.subscribe_in(
                    &state,
                    window,
                    move |this, _, event: &TableEvent, window, cx| match event {
                        TableEvent::SelectRow(_) if pending.get() > 0 => {
                            pending.set(pending.get() - 1);
                        }
                        TableEvent::SelectRow(row) => {
                            this.view_event(&target, ViewEvent::RowSelect(*row), window, cx);
                        }
                        TableEvent::DoubleClickedRow(row) => {
                            this.view_event(&target, ViewEvent::RowActivate(*row), window, cx);
                        }
                        _ => {}
                    },
                );
                ComponentTable {
                    state,
                    synced_selections,
                    _events: events,
                }
            });
        let selected = model.selected.filter(|&row| row < model.rows.len());
        let state = table.state.read(cx);
        if state.delegate().model != model || state.selected_row() != selected {
            table.state.update(cx, |state, cx| {
                let columns_changed = state.delegate().model.columns != model.columns;
                state.delegate_mut().model = model;
                if columns_changed {
                    state.refresh(cx);
                }
                if state.selected_row() != selected {
                    if let Some(row) = selected {
                        // The component emits the same deferred event for setters and input.
                        table
                            .synced_selections
                            .set(table.synced_selections.get() + 1);
                        state.set_selected_row(row, cx);
                    } else {
                        state.clear_selection(cx);
                    }
                }
                cx.notify();
            });
        }
        let state = table.state.clone();
        let summary = state.read(cx).delegate().model.summary.clone();
        let open = cx.listener({
            let state = state.clone();
            move |this, _: &OpenRow, window, cx| {
                if let Some(row) = state.read(cx).selected_row() {
                    this.view_event(&target, ViewEvent::RowActivate(row), window, cx);
                }
            }
        });
        let table_view = self.fill_width(cx, move |_, width, _, cx| {
            let stacked = state.update(cx, |state, cx| {
                if state.delegate().width != width {
                    state.delegate_mut().width = width;
                    state.refresh(cx);
                }
                state.delegate().rest().is_none()
            });
            let height = if stacked {
                STACKED_ROW_HEIGHT
            } else {
                TREE_ROW_HEIGHT
            };
            DataTable::new(&state)
                .bordered(false)
                .with_size(Size::Size(px(height)))
                .header_row_height(px(TREE_ROW_HEIGHT))
                .into_any_element()
        });
        let table_view = div()
            .size_full()
            .on_action(open)
            .child(table_view)
            .into_any_element();
        if summary.is_empty() {
            return table_view;
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(div().flex_1().min_h_0().child(table_view))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .px_2()
                    .py_1()
                    .text_color(text_muted())
                    .child(summary.clone())
                    .child(
                        Probe::new(format!("{prefix}.summary"), Role::Text, summary.clone())
                            .element(&self.frame),
                    ),
            )
            .into_any_element()
    }
}

fn tree_item(node: &retrowork_platform::TreeNode) -> TreeItem {
    let mut item = TreeItem::new(node.id.clone(), node.display_label())
        .children(node.children.iter().map(tree_item))
        .expanded(node.expanded);
    if node.is_folder && node.children.is_empty() {
        item = item
            .child(TreeItem::new(format!("placeholder-{}", node.id), "Loading…").disabled(true));
    }
    item
}

struct Rows {
    prefix: String,
    frame: SharedFrame,
    model: TableModel,
    /// The width the table was last laid out for.
    width: f32,
}

impl Rows {
    /// The width of the column without one of its own, or `None` while the rows
    /// stack their cells in a single column.
    fn rest(&self) -> Option<f32> {
        rest_width(&self.model.columns, self.width)
    }
}

impl TableDelegate for Rows {
    fn columns_count(&self, _: &App) -> usize {
        match self.rest() {
            Some(_) => self.model.columns.len(),
            None => 1,
        }
    }

    fn rows_count(&self, _: &App) -> usize {
        self.model.rows.len()
    }

    fn column(&self, index: usize, _: &App) -> Column {
        let (title, width) = match self.rest() {
            Some(rest) => {
                let column = &self.model.columns[index];
                (column.title.clone(), column.width.unwrap_or(rest))
            }
            None => (stacked_title(&self.model.columns), self.width),
        };
        Column::new(index.to_string(), title)
            .width(px(width))
            .resizable(false)
            .movable(false)
            // Cells use the full height of their row.
            .paddings(gpui::Edges {
                left: px(8.),
                right: px(8.),
                ..Default::default()
            })
    }

    fn render_last_empty_col(
        &mut self,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        // The columns fill the table.
        div()
    }

    fn render_tr(
        &mut self,
        row: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let id = format!("{}.row.{row}", self.prefix);
        div().id(eid(id.clone())).relative().when_some(
            self.model.rows.get(row),
            |element, row_data| {
                let cells = &row_data.cells;
                element.child(
                    Probe::new(id, Role::Row, cells.last().cloned().unwrap_or_default())
                        .value(row_value(row_data))
                        .selected(self.model.selected == Some(row))
                        .element(&self.frame),
                )
            },
        )
    }

    fn render_td(
        &mut self,
        row: usize,
        col: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let data = &self.model.rows[row];
        let cell = if self.rest().is_some() {
            // The first cell says what the colour stands for, such as an
            // error; the text of the row stays easy to read.
            let tone = if col == 0 { data.tone } else { Tone::Normal };
            let text = self.cell_label(row, col, cx).unwrap_or_default();
            let icon = data.kind.filter(|_| col == 0).map(row_icon);
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .line_height(px(TREE_ROW_HEIGHT))
                .text_color(theme::tone(tone))
                .children(icon)
                .child(cut(div(), &self.model.columns[col]).child(text))
                .into_any_element()
        } else {
            let id = format!("{}.stacked.{row}", self.prefix);
            stacked_row(&self.model.columns, data, id, &self.frame).into_any_element()
        };
        div()
            .size_full()
            .when(self.model.selected == Some(row), |cell| {
                cell.font_weight(gpui::FontWeight::BOLD)
            })
            .child(cell)
    }

    fn cell_label(&self, row: usize, col: usize, _: &App) -> Option<SharedString> {
        let cells = &self.model.rows.get(row)?.cells;
        match self.rest() {
            Some(_) => cells.get(col).cloned().map(Into::into),
            None => Some(cells.join(", ").into()),
        }
    }
}
