//! Native and built-in view content.

use super::{
    tables::{STACKED_ROW_HEIGHT, cut, rest_width, row_value, stacked_row, stacked_title},
    *,
};
use crate::views::row_icon;
use gpui::component::{Sizable as _, h_resizable, resizable_panel, v_resizable};
use retrowork_platform::{MarkdownModel, MenuContext, ModuleFailure, TableColumn, TableRow};

/// The least width that a list and the text beside it have each. In a place
/// with less room the text is below the list.
const LEAST_BESIDE: f32 = 320.;
/// The share of the width that a list has at first when a text is beside it.
const LIST_SHARE: f32 = 0.45;
/// The height that a list has at first above its text, and the least height
/// of both.
const LIST_HEIGHT: f32 = 220.;
const LEAST_BELOW: f32 = 80.;

impl Workbench {
    /// What a module drew in `view`, with the menu that modules contribute to it.
    /// A press that the content uses itself does not open it.
    fn with_menu(&self, drawn: AnyElement, view: ViewId, cx: &mut Context<Self>) -> AnyElement {
        let context = MenuContext::Content(view.clone());
        if (self.platform.contributions().context_menu_items(&context)).is_empty() {
            return drawn;
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(drawn)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.content_right_clicked(&view, event.position, window, cx);
                }),
            )
            .into_any_element()
    }

    pub(in crate::workbench) fn render_content(
        &mut self,
        prefix: String,
        target: ViewTarget,
        content: ViewContent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match content {
            ViewContent::Native(model) => {
                let renderers = self
                    .platform
                    .services()
                    .get::<crate::views::ViewRenderers>();
                let drawn = renderers.and_then(|registry| {
                    registry.render(
                        &model,
                        (prefix.clone(), target.clone()),
                        Rc::clone(&self.frame),
                        (&mut self.native_focus, &mut self.entered_pane),
                        window,
                        cx,
                    )
                });
                let drawn = match drawn.transpose() {
                    Ok(drawn) => drawn,
                    Err(failure) => return self.render_failure(&prefix, &failure, cx),
                };
                match (drawn, target) {
                    (Some(drawn), ViewTarget::View(view)) => self.with_menu(drawn, view, cx),
                    (Some(drawn), ViewTarget::Document(_)) => drawn,
                    (None, _) => {
                        self.hint(&prefix, &format!("No renderer for {}", model.type_name()))
                    }
                }
            }
            ViewContent::EditPreview(files) => {
                self.render_edit_preview(&prefix, target, files, window, cx)
            }
            ViewContent::Tree(model) => self.render_tree(prefix, target, model, window, cx),
            ViewContent::TreeForm(tree, form) => {
                self.render_tree_form(prefix, target, (tree, form), window, cx)
            }
            ViewContent::TreeText(tree, text) => {
                let list = self.render_tree(prefix.clone(), target.clone(), tree, window, cx);
                let text = self.render_text(format!("{prefix}.text"), target, text, window, cx);
                self.with_text(&prefix, list, text, cx)
            }
            ViewContent::TreeMarkdown(tree, text) => {
                let list = self.render_tree(prefix.clone(), target.clone(), tree, window, cx);
                let text = self.render_markdown(prefix.clone(), target, text, window, cx);
                self.with_text(&prefix, list, text, cx)
            }
            ViewContent::ComponentTable(model) => {
                self.render_component_table(prefix, target, model, window, cx)
            }
            ViewContent::TableText(table, text) => {
                self.render_table_text(prefix, target, (table, text), window, cx)
            }
            ViewContent::InputText(model, input) => {
                let field = self.render_view_input(&prefix, &target, input.as_ref(), window, cx);
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .child(self.render_text(prefix, target, model, window, cx)),
                    )
                    .children(field)
                    .into_any_element()
            }
            ViewContent::InputForm(lines, input) => {
                let field = self.render_view_input(&prefix, &target, Some(&input), window, cx);
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(
                        lines
                            .into_iter()
                            .map(|line| div().text_color(theme::tone(line.tone)).child(line.text)),
                    )
                    .children(field)
                    .into_any_element()
            }
            ViewContent::Table(model) => self.render_table(prefix, target, model, window, cx),
            // A document's source and a review are drawn by their editor group.
            ViewContent::Source(_) | ViewContent::Review(_) => {
                self.hint("source", "This content requires a document")
            }
            ViewContent::Chooser(_) => self.hint(&prefix, "This list opens over the window"),
            ViewContent::Text(model) => self.render_text(prefix, target, model, window, cx),
            ViewContent::Markdown(model) => self.render_markdown(prefix, target, model, window, cx),
            ViewContent::Properties(model) => self.render_properties(prefix, model),
            ViewContent::Failed(failure) => self.render_failure(&prefix, &failure, cx),
        }
    }

    /// Stands in for what a failed module would show.
    fn render_failure(
        &self,
        prefix: &str,
        failure: &ModuleFailure,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const ADVICE: &str = "Its commands and views are off until RetroWork restarts. \
                              Everything else works on.";
        let [told, restart] = ["failure", "restart"].map(|id| format!("{prefix}.{id}"));
        let line = || div().relative().max_w_full().text_center();
        let failure = failure.to_string();
        let probe = Probe::new(told, Role::Text, failure.clone()).element(&self.frame);
        let pressed = restart.clone();
        let button = Button::new(eid(restart.clone()))
            .label("Restart")
            .small()
            .on_click(cx.listener(move |this, _, window, cx| {
                this.activated(&pressed);
                // The window does not close while a dialog is open.
                if this.dialog_view {
                    this.close_dialog_view(window, cx);
                }
                this.execute(&CommandId::literal(COMMAND_RESTART), None, window, cx);
            }));
        let probed = Probe::new(restart, Role::Button, "Restart").element(&self.frame);
        div()
            .id(eid(format!("{prefix}.failed")))
            .size_full()
            .overflow_y_scroll()
            .p_3()
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .child(
                Icon::new(IconName::CircleX)
                    .size(px(18.))
                    .flex_none()
                    .text_color(theme::tone(Tone::Error)),
            )
            .child(line().child(failure).child(probe))
            .child(line().text_color(text_muted()).child(ADVICE))
            .child(div().relative().flex_none().child(button).child(probed))
            .into_any_element()
    }

    /// A table with the text about its selected row beside it, or below it in
    /// a narrow place. An empty table says so without a text.
    fn render_table_text(
        &mut self,
        prefix: String,
        target: ViewTarget,
        (table, text): (TableModel, MarkdownModel),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_empty = table.rows.is_empty();
        let table = self.render_component_table(prefix.clone(), target.clone(), table, window, cx);
        if is_empty {
            return table;
        }
        let text = self.render_markdown(prefix.clone(), target, text, window, cx);
        self.with_text(&prefix, table, text, cx)
    }

    /// A list with the text about its selected row beside it, or below it in a
    /// narrow place.
    fn with_text(
        &self,
        prefix: &str,
        list: AnyElement,
        text: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let [beside, below] = ["beside", "below"].map(|place| format!("{prefix}.{place}"));
        self.fill_width(cx, move |_, width, _, _| {
            let (parts, size, least) = if width >= 2. * LEAST_BESIDE {
                (h_resizable(eid(beside)), width * LIST_SHARE, LEAST_BESIDE)
            } else {
                (v_resizable(eid(below)), LIST_HEIGHT, LEAST_BELOW)
            };
            let part = || resizable_panel().size_range(px(least)..Pixels::MAX);
            (parts.child(part().size(px(size)).child(list)))
                .child(part().child(text))
                .into_any_element()
        })
    }

    fn render_table(
        &mut self,
        prefix: String,
        target: ViewTarget,
        model: TableModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let TableModel {
            columns,
            rows,
            selected,
            filter,
            summary,
        } = model;
        // The documents share one filter field, which shows the filter of the
        // active document in the group that has the focus.
        let filter_input = match &target {
            ViewTarget::Document(_) if prefix == self.focused_prefix() => Some(&self.filter_input),
            ViewTarget::Document(_) => None,
            ViewTarget::View(view) => self.view_inputs.get(view),
        };
        let filter_bar = filter.zip(filter_input).map(|(filter, entity)| {
            let input = entity.read(cx);
            let focused = input.focus_handle(cx).is_focused(window);
            let shown = input.value().to_string();
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap_3()
                .px_2()
                .py_1()
                .bg(chrome())
                .border_b_1()
                .border_color(border_light())
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .child(Input::new(entity).small())
                        .child(
                            Probe::new(
                                format!("{prefix}.filter"),
                                Role::TextField,
                                filter.placeholder,
                            )
                            .value(shown)
                            .focused(focused)
                            .element(&self.frame),
                        ),
                )
                .child(
                    div()
                        .relative()
                        .flex_none()
                        .text_color(text_muted())
                        .child(summary.clone())
                        .child(
                            Probe::new(format!("{prefix}.summary"), Role::Text, summary.clone())
                                .element(&self.frame),
                        ),
                )
        });

        let table = self.fill_width(cx, move |this, width, _, cx| {
            let stacked = rest_width(&columns, width).is_none();
            this.render_rows(prefix, target, (columns, rows, selected), stacked, cx)
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(filter_bar)
            .child(div().flex_1().min_h_0().child(table))
            .into_any_element()
    }

    /// The header and rows of a table. Each row has its cells side by side, or
    /// one above the other when `stacked`.
    fn render_rows(
        &mut self,
        prefix: String,
        target: ViewTarget,
        (columns, rows, selected): (Vec<TableColumn>, Rc<Vec<TableRow>>, Option<usize>),
        stacked: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cell = |width: Option<f32>| {
            let cell = div().px_2().truncate();
            match width {
                Some(width) => cell.w(px(width)).flex_none(),
                None => cell.flex_1().min_w_0(),
            }
        };
        let titles = if stacked {
            vec![cell(None).child(stacked_title(&columns))]
        } else {
            (columns.iter())
                .map(|column| cell(column.width).child(column.title.clone()))
                .collect()
        };
        let header = div()
            .h(px(ROW_HEIGHT + 2.))
            .flex_none()
            .flex()
            .items_center()
            .bg(chrome())
            .border_b_1()
            .border_color(border())
            .text_color(text_muted())
            .children(titles);

        let body = if rows.is_empty() {
            self.hint(&prefix, "No records match.")
        } else {
            let row_prefix = prefix.clone();
            let scroll = self.lists.entry(prefix.clone()).or_default().clone();
            let context = match &target {
                ViewTarget::View(view) => Some(MenuContext::ListRow(view.clone())),
                ViewTarget::Document(_) => None,
            };
            uniform_list(
                eid(format!("{prefix}.rows")),
                rows.len(),
                cx.processor(move |this: &mut Self, range: Range<usize>, _, cx| {
                    range
                        .map(|index| {
                            let row = &rows[index];
                            let is_selected = selected == Some(index);
                            let element_id = format!("{row_prefix}.row.{index}");
                            let target = target.clone();
                            let clicked = context.clone();
                            div()
                                .id(eid(element_id.clone()))
                                .relative()
                                .h(px(if stacked {
                                    STACKED_ROW_HEIGHT
                                } else {
                                    ROW_HEIGHT
                                }))
                                .w_full()
                                .flex()
                                .items_center()
                                .map(|this| {
                                    if is_selected {
                                        this.bg(selection()).text_color(selection_text())
                                    } else {
                                        this.text_color(theme::tone(row.tone))
                                            .when(index % 2 == 1, |this| this.bg(stripe()))
                                            .hover(|style| style.bg(hover()))
                                    }
                                })
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    if let Some(context) = &clicked {
                                        this.pointed_at(context, window, cx);
                                    }
                                    this.view_event(
                                        &target,
                                        ViewEvent::RowSelect(index),
                                        window,
                                        cx,
                                    );
                                }))
                                .when_some(context.clone(), |row, context| {
                                    row.on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(
                                            move |this, event: &MouseDownEvent, window, cx| {
                                                this.right_clicked(
                                                    context.clone(),
                                                    ViewEvent::RowSelect(index),
                                                    event.position,
                                                    window,
                                                    cx,
                                                );
                                            },
                                        ),
                                    )
                                })
                                .map(|line| {
                                    if stacked {
                                        let id = format!("{row_prefix}.stacked.{index}");
                                        let cells = stacked_row(&columns, row, id, &this.frame);
                                        return line.px_2().child(cells);
                                    }
                                    let cells = row.cells.iter().zip(&columns).enumerate();
                                    line.children(cells.map(|(index, (text, column))| {
                                        let cell = cut(cell(column.width), column);
                                        match (index, row.kind) {
                                            (0, Some(kind)) => cell
                                                .flex()
                                                .items_center()
                                                .gap_1()
                                                .child(row_icon(kind))
                                                .child(div().truncate().child(text.clone())),
                                            _ => cell.child(text.clone()),
                                        }
                                    }))
                                })
                                .child(
                                    Probe::new(
                                        element_id,
                                        Role::Row,
                                        row.cells.last().cloned().unwrap_or_default(),
                                    )
                                    .value(row_value(row))
                                    .selected(is_selected)
                                    .element(&this.frame),
                                )
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&scroll)
            .size_full()
            .into_any_element()
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_properties(&mut self, prefix: String, model: PropertyModel) -> AnyElement {
        if model.rows.is_empty() {
            return self.hint(&prefix, &model.empty_hint);
        }
        let scroll = self.scrolls.entry(prefix.clone()).or_default().clone();
        let rows = model.rows.into_iter().map(|(name, value)| {
            let slug: String = name
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_lowercase()
                    } else {
                        '-'
                    }
                })
                .collect();
            div()
                .relative()
                .min_h(px(ROW_HEIGHT))
                .flex()
                .items_center()
                .border_b_1()
                .border_color(border_light())
                .child(
                    div()
                        .w(px(110.))
                        .flex_none()
                        .px_2()
                        .text_color(text_muted())
                        .child(name.clone()),
                )
                .child(div().flex_1().min_w_0().px_2().child(value.clone()))
                .child(
                    Probe::new(format!("{prefix}.prop.{slug}"), Role::Property, name)
                        .value(value)
                        .element(&self.frame),
                )
        });
        div()
            .id(eid(format!("{prefix}.props")))
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .children(rows)
            .into_any_element()
    }
}
