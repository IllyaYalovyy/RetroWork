//! Native and built-in view content.

use super::{
    tables::{STACKED_ROW_HEIGHT, rest_width, stacked_row, stacked_title},
    *,
};
use crate::views::row_icon;
use gpui::component::{Sizable as _, button::Button};
use retrowork_platform::{MenuContext, RowKind, TableColumn, TableRow, TreeNode};

/// The narrowest a wrapped tree label gets, so that a few words fit on each
/// line however deep its row is.
const WRAPPED_LABEL_WIDTH: f32 = 120.;

impl Workbench {
    pub(in crate::workbench) fn render_content(
        &mut self,
        prefix: String,
        target: ViewTarget,
        content: ViewContent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match content {
            ViewContent::Native(model) => self
                .platform
                .services()
                .get::<crate::views::ViewRenderers>()
                .and_then(|registry| {
                    registry.render(
                        &model,
                        (prefix.clone(), target),
                        Rc::clone(&self.frame),
                        &mut self.native_focus,
                        window,
                        cx,
                    )
                })
                .unwrap_or_else(|| {
                    self.hint(&prefix, &format!("No renderer for {}", model.type_name()))
                }),
            ViewContent::EditPreview(files) => self.render_edit_preview(&prefix, target, files, cx),
            ViewContent::Tree(model) => self.render_tree(prefix, target, model, window, cx),
            ViewContent::ComponentTree(model) => {
                self.render_component_tree(prefix, target, model, window, cx)
            }
            ViewContent::ComponentTable(model) => {
                self.render_component_table(prefix, target, model, window, cx)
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
                            .child(self.render_text(prefix, model, window, cx)),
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
            ViewContent::Source(model) => self.render_source(target, model, window, cx),
            ViewContent::Text(model) => self.render_text(prefix, model, window, cx),
            ViewContent::Properties(model) => self.render_properties(prefix, model),
        }
    }

    /// The input field above a docked view's content, if it has one.
    fn render_view_input(
        &mut self,
        prefix: &str,
        target: &ViewTarget,
        model: Option<&InputModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let (ViewTarget::View(view), Some(model)) = (target, model) else {
            return None;
        };
        let input = self.prepare_submitted_input(view, model, window, cx);
        let state = input.read(cx);
        let focused = state.focus_handle(cx).is_focused(window);
        let value = state.value().to_string();
        let buttons = model.actions.iter().map(|action| {
            let id = format!("{prefix}.input.{}", action.id);
            let input = input.clone();
            let target = target.clone();
            let action = action.clone();
            let button = Button::new(eid(id.clone()))
                .label(action.label)
                .small()
                .disabled(!action.enabled)
                .on_click(cx.listener({
                    let id = id.clone();
                    let action = action.id.to_owned();
                    move |this, _: &ClickEvent, window, cx| {
                        let text = input.read(cx).value().to_string();
                        this.activated(&id);
                        this.view_event(
                            &target,
                            ViewEvent::InputAction {
                                action: action.clone(),
                                text,
                            },
                            window,
                            cx,
                        );
                    }
                }));
            div().relative().flex_none().child(button).child(
                Probe::new(&id, Role::Button, action.label)
                    .disabled_reason((!action.enabled).then(|| "Action unavailable".into()))
                    .element(&self.frame),
            )
        });
        Some(
            div()
                .flex_none()
                .flex()
                // In a narrow dock the caption, field and buttons take a row each.
                .flex_wrap()
                .items_center()
                .gap_x_2()
                .gap_y_1()
                .px_2()
                .py_1()
                .bg(chrome())
                .border_b_1()
                .border_color(border_light())
                .when_some(model.caption.clone(), |row, caption| {
                    row.child(
                        div()
                            .relative()
                            .max_w_full()
                            .truncate()
                            .text_sm()
                            .child(caption.clone())
                            .child(
                                Probe::new(format!("{prefix}.input.caption"), Role::Text, caption)
                                    .element(&self.frame),
                            ),
                    )
                })
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_w(px(160.))
                        .child(Input::new(&input).small())
                        .child(
                            Probe::new(
                                format!("{prefix}.input"),
                                Role::TextField,
                                model.placeholder.clone(),
                            )
                            .value(value)
                            .focused(focused)
                            .element(&self.frame),
                        ),
                )
                .children(buttons),
        )
    }

    fn render_tree(
        &mut self,
        prefix: String,
        target: ViewTarget,
        model: TreeModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let input = self.render_view_input(&prefix, &target, model.input.as_ref(), window, cx);
        let nodes = model.visible();
        let scroll = self.follow_editor(&prefix, &model, &nodes, window, cx);
        if nodes.is_empty() {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .children(input)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(self.hint(&prefix, &model.empty_hint)),
                )
                .into_any_element();
        }
        let context = match &target {
            ViewTarget::View(view) => Some(MenuContext::TreeNode(view.clone())),
            ViewTarget::Document(_) => None,
        };
        let rows = nodes.into_iter().map(|(depth, node)| {
            let selected = model.selected.as_deref() == Some(node.id.as_str());
            let element_id = format!("{prefix}.node.{}", node.id);
            let (node_id, is_folder) = (node.id.clone(), node.is_folder);
            let target_disclosure = is_folder && node.kind == Some(RowKind::Target);
            let opens_source = node.kind == Some(RowKind::Module);
            let retries = node.kind == Some(RowKind::Retry);
            let output = node.kind == Some(RowKind::Output);
            let wraps = retries || output || node.kind == Some(RowKind::Message);
            let target = target.clone();
            let disclosure_target = target.clone();
            let disclosure_node = node_id.clone();
            let disclosure_context = context.clone();
            let clicked = context.clone();
            let clicked_list = prefix.clone();
            let label = node.display_label();
            let marker = match (node.is_folder, node.expanded) {
                (true, true) => "▾",
                (true, false) => "▸",
                (false, _) => "",
            };
            div()
                .id(eid(element_id.clone()))
                .relative()
                .flex()
                .map(|row| {
                    if wraps {
                        row.min_h(px(ROW_HEIGHT)).items_start()
                    } else {
                        row.h(px(ROW_HEIGHT)).items_center()
                    }
                })
                .gap_1()
                .pr_2()
                .map(|row| {
                    let indent = 16. * depth as f32;
                    if wraps {
                        // Deep explanations give up indentation, not text.
                        row.pl(px(6.)).child(div().w(px(indent)))
                    } else {
                        row.pl(px(6. + indent))
                    }
                })
                .map(|this| {
                    if selected {
                        this.bg(selection()).text_color(selection_text())
                    } else {
                        this.hover(|style| style.bg(hover()))
                    }
                })
                .when(
                    node.kind == Some(RowKind::Project { active: true }),
                    |row| {
                        row.child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .bottom_0()
                                .w(px(3.))
                                .bg(if selected { selection_text() } else { accent() }),
                        )
                    },
                )
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    if let Some(context) = &clicked {
                        this.pointed_at(context, window, cx);
                    }
                    if let Some(list) = this.scrolls.get_mut(&clicked_list) {
                        list.clicked = Some(node_id.clone());
                    }
                    let event = if is_folder
                        && !(target_disclosure || opens_source && event.click_count() > 1)
                    {
                        ViewEvent::TreeToggle(node_id.clone())
                    } else if retries || event.click_count() > 1 {
                        ViewEvent::TreeActivate(node_id.clone())
                    } else {
                        ViewEvent::TreeSelect(node_id.clone())
                    };
                    this.view_event(&target, event, window, cx);
                }))
                .when_some(context.clone(), |row, context| {
                    let node = node.id.clone();
                    row.on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            let select = ViewEvent::TreeSelect(node.clone());
                            this.right_clicked(context.clone(), select, event.position, window, cx);
                        }),
                    )
                })
                // A wrapped label uses the room of the marker it never has.
                .children((!wraps).then(|| {
                    let id = format!("{element_id}.disclosure");
                    div()
                        .id(eid(id.clone()))
                        .w(px(12.))
                        .flex_none()
                        .child(marker)
                        .when(target_disclosure, |marker| {
                            marker
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    if let Some(context) = &disclosure_context {
                                        this.pointed_at(context, window, cx);
                                    }
                                    let event = ViewEvent::TreeToggle(disclosure_node.clone());
                                    this.view_event(&disclosure_target, event, window, cx);
                                }))
                                .child(
                                    Probe::new(id, Role::Button, "Toggle modules")
                                        .element(&self.frame),
                                )
                        })
                }))
                .children(node.kind.filter(|_| !output).map(|kind| {
                    div()
                        .h(px(ROW_HEIGHT))
                        .flex_none()
                        .flex()
                        .items_center()
                        .child(row_icon(kind))
                }))
                .tooltip({
                    let label = label.clone();
                    move |window, cx| Tooltip::new(label.clone()).build(window, cx)
                })
                .child(
                    div()
                        .min_w_0()
                        .line_height(px(ROW_HEIGHT))
                        .map(|label| {
                            if wraps {
                                label.flex_1().min_w(px(WRAPPED_LABEL_WIDTH))
                            } else {
                                label.truncate()
                            }
                        })
                        .when(output, |label| {
                            label.font_family(cx.theme().mono_font_family.clone())
                        })
                        .child(node.label.clone()),
                )
                .children(
                    node.status
                        .iter()
                        .map(|status| div().flex_none().child(status.clone())),
                )
                .child(
                    Probe::new(element_id, Role::TreeItem, label)
                        .selected(selected)
                        .value(match (node.is_folder, node.expanded) {
                            (true, true) => "expanded",
                            (true, false) => "collapsed",
                            (false, _) => "leaf",
                        })
                        .element(&self.frame),
                )
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(input)
            .child(
                div()
                    .id(eid(format!("{prefix}.tree")))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .py_1()
                    .children(rows),
            )
            .into_any_element()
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
        let filter_input = match &target {
            ViewTarget::Document(_) => Some(&self.filter_input),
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
            let scroll = self.list(&prefix).scroll.clone();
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
                                        let cell = cell(column.width);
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
                                    .value(row.cells.join("\t"))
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

    fn scroll(&mut self, prefix: &str) -> &mut ScrollState {
        self.scrolls.entry(prefix.to_owned()).or_default()
    }

    /// The scroll position of a tree that shows `nodes`. In a tree that follows
    /// the editor, a change of the selection or of what it follows brings the
    /// selected node into view, and so does showing the tree again after other
    /// views. Having no selected node is a place to move from. A node in view
    /// stays there when rows above it come and go.
    fn follow_editor(
        &mut self,
        prefix: &str,
        model: &TreeModel,
        nodes: &[(usize, &TreeNode)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ScrollHandle {
        let frame = self.frame.borrow().frame;
        let state = self.scroll(prefix);
        if state.drawn.replace(frame) != Some(frame - 1) {
            (state.followed, state.clicked) = (None, None);
            // A scroll uses the area measured in the frame before it.
            if model.follows.is_some() {
                let workbench = cx.weak_entity();
                window.defer(cx, move |_, cx| {
                    let _ = workbench.update(cx, |_, cx| cx.notify());
                });
            }
            return state.handle.clone();
        }
        let followed = (model.follows).map(|follows| (model.selected.clone(), follows));
        let selected = followed
            .as_ref()
            .and_then(|(selected, _)| selected.as_ref());
        let row = selected.and_then(|id| nodes.iter().position(|(_, node)| &node.id == id));
        let was_shown = state.row.is_some_and(|row| state.shows(row));
        if state.followed != followed {
            let clicked = state.clicked.take();
            if let Some(row) = row
                // Moving a row the user just clicked would put another row
                // under the second click of a double click. The click may be
                // an old one that left the caret in place, so look again.
                && !(clicked.as_ref() == selected && state.shows(row))
            {
                state.handle.scroll_to_item(row);
            }
            state.followed = followed;
        } else if let Some(row) = row.filter(|row| was_shown && state.row != Some(*row)) {
            state.handle.scroll_to_item(row);
        }
        state.row = row;
        state.handle.clone()
    }

    fn list(&mut self, prefix: &str) -> &mut ListState {
        self.lists.entry(prefix.to_owned()).or_default()
    }

    pub(in crate::workbench) fn render_text<
        Lines: std::ops::Deref<Target = Vec<TextLine>> + Clone + 'static,
    >(
        &mut self,
        prefix: String,
        model: TextModel<Lines>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let TextModel {
            lines,
            empty_hint,
            header,
            selected,
        } = model;
        let header = header.map(|line| {
            div()
                .relative()
                .flex_none()
                .h(px(ROW_HEIGHT + 4.))
                .px_2()
                .flex()
                .items_center()
                .bg(chrome())
                .border_b_1()
                .border_color(border_light())
                .text_color(theme::tone(line.tone))
                .child(div().truncate().child(line.text.clone()))
                .child(
                    Probe::new(format!("{prefix}.header"), Role::Text, line.text)
                        .element(&self.frame),
                )
        });
        let list = self.list(&prefix);
        let body = if lines.is_empty() {
            list.seen_len = 0;
            list.seen_selected = None;
            self.hint(&prefix, &empty_hint)
        } else {
            match selected.filter(|&line| line < lines.len()) {
                // Bring a newly selected line into view.
                Some(line) if list.seen_selected != Some(line) => {
                    list.scroll.scroll_to_item(line, ScrollStrategy::Center);
                }
                Some(_) => {}
                // Follow new output.
                None if lines.len() != list.seen_len => {
                    list.scroll
                        .scroll_to_item(lines.len() - 1, ScrollStrategy::Bottom);
                }
                None => {}
            }
            list.seen_len = lines.len();
            list.seen_selected = selected;
            let scroll = list.scroll.clone();
            self.text_lines(&prefix, lines, selected, &scroll, cx)
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(header)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn text_lines<Lines: std::ops::Deref<Target = Vec<TextLine>> + Clone + 'static>(
        &self,
        prefix: &str,
        lines: Lines,
        selected: Option<usize>,
        scroll: &UniformListScrollHandle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let prefix = prefix.to_owned();
        uniform_list(
            eid(format!("{prefix}.lines")),
            lines.len(),
            cx.processor(move |this: &mut Self, range: Range<usize>, _, _| {
                range
                    .map(|index| {
                        let line = &lines[index];
                        let is_selected = selected == Some(index);
                        div()
                            .id(eid(format!("{prefix}.line.{index}")))
                            .relative()
                            .h(px(ROW_HEIGHT))
                            .w_full()
                            .px_2()
                            .flex()
                            .items_center()
                            .map(|this| {
                                if is_selected {
                                    this.bg(selection()).text_color(selection_text())
                                } else {
                                    this.text_color(theme::tone(line.tone))
                                }
                            })
                            .tooltip({
                                let lines = lines.clone();
                                let frame = this.frame.clone();
                                let id = format!("{prefix}.line.{index}.tooltip");
                                move |window, cx| {
                                    let label = lines[index].text.clone();
                                    let frame = frame.clone();
                                    let id = id.clone();
                                    Tooltip::element(move |_, _| {
                                        div()
                                            .relative()
                                            .max_w(px(960.))
                                            .whitespace_normal()
                                            .child(label.clone())
                                            .child(
                                                Probe::new(id.clone(), Role::Text, label.clone())
                                                    .element(&frame),
                                            )
                                    })
                                    .build(window, cx)
                                }
                            })
                            .child(div().truncate().child(line.text.clone()))
                            .child(
                                Probe::new(
                                    format!("{prefix}.line.{index}"),
                                    Role::Text,
                                    line.text.clone(),
                                )
                                .selected(is_selected)
                                .element(&this.frame),
                            )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(scroll)
        .size_full()
        .into_any_element()
    }

    fn render_properties(&mut self, prefix: String, model: PropertyModel) -> AnyElement {
        if model.rows.is_empty() {
            return self.hint(&prefix, &model.empty_hint);
        }
        let scroll = self.scroll(&prefix).handle.clone();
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
