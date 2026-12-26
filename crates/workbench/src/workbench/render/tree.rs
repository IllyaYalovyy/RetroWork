//! Trees: files, packages, changes, symbols and results. Only the rows in view
//! are drawn, however many there are.
//!
//! A press in a tree gives it the keyboard. The arrow keys then move its
//! selection, Enter opens the selected row, Space presses its checkbox or
//! shows its file without leaving the tree, and Escape goes back to the
//! document. Other keys run the items of the tree's context menu that name
//! them.

use super::*;
use gpui::{
    ListAlignment, ListState,
    component::{checkbox::Checkbox, scroll::ScrollableElement as _},
    list,
};
use retrowork_platform::{MenuContext, RowAction, RowKind, TreeNode, changes::Staged};

/// Height of a row whose label does not wrap.
pub(super) const TREE_ROW_HEIGHT: f32 = 22.;
/// How much further to the right each level starts.
const INDENT: f32 = 14.;
/// The narrowest a wrapped label gets, so that a few words fit on each line
/// however deep its row is.
const WRAPPED_LABEL_WIDTH: f32 = 120.;
/// How far beyond the view the heights of rows are known.
const MEASURED_BEYOND: f32 = 200.;

/// The rows of a tree as one frame draws them, and what they share.
struct Tree {
    prefix: String,
    target: ViewTarget,
    /// Each visible node with its depth.
    rows: Vec<(usize, TreeNode)>,
    /// The context of the menu of its rows, in a docked view.
    context: Option<MenuContext>,
    selected: Option<String>,
    /// Whether the tree has the keyboard.
    focused: bool,
    /// Whether any row can be opened, which gives every row a place for the
    /// marker that shows it.
    has_folders: bool,
    /// Whether several projects are listed, so that the active one is marked.
    several: bool,
}

/// What a tree keeps from one frame to the next.
pub(in crate::workbench) struct DrawnTree {
    /// Where the rows are.
    list: ListState,
    /// What tells the rows apart: the node, and the text of one that is as high as
    /// its text needs.
    rows: Vec<(String, Option<String>)>,
    /// A row that has to come into view and was not seen there yet.
    wanted: Option<usize>,
    /// Where the tree keeps the keyboard.
    pub(in crate::workbench) focus: FocusHandle,
    /// The last frame that drew the tree.
    drawn: Option<u64>,
    /// The selected node, if any, and what it followed in the last frame of a
    /// tree that follows the editor.
    followed: Option<(Option<String>, Followed)>,
    /// The row of that node.
    row: Option<usize>,
    /// The node clicked last, until the editor moves.
    clicked: Option<String>,
}

impl DrawnTree {
    fn new(focus: FocusHandle) -> Self {
        Self {
            list: ListState::new(0, ListAlignment::Top, px(MEASURED_BEYOND)),
            rows: Vec::new(),
            wanted: None,
            focus,
            drawn: None,
            followed: None,
            row: None,
            clicked: None,
        }
    }

    /// Takes over the rows to draw. Those that stay keep their place on the
    /// screen when others come and go.
    fn show(&mut self, rows: &[(usize, TreeNode)]) {
        let text = |node: &TreeNode| wraps(node).then(|| node.label.clone());
        let same = |((id, shown), (_, node)): &(&(String, Option<String>), &(usize, TreeNode))| {
            *id == node.id && shown.as_ref() == wraps(node).then_some(&node.label)
        };
        let before = (self.rows.iter().zip(rows)).take_while(same).count();
        if before == self.rows.len() && before == rows.len() {
            return;
        }
        let rest = self.rows.len().min(rows.len()) - before;
        let after = (self.rows.iter().rev().zip(rows.iter().rev()))
            .take(rest)
            .take_while(same)
            .count();
        let old = before..self.rows.len() - after;
        let new = &rows[before..rows.len() - after];
        self.list.splice(old.clone(), new.len());
        // Until a row is drawn, it counts as one that does not wrap.
        self.list = (self.list.clone()).with_uniform_item_height(px(TREE_ROW_HEIGHT));
        let new = new.iter().map(|(_, node)| (node.id.clone(), text(node)));
        self.rows.splice(old, new);
        self.wanted = None;
    }

    /// Whether any of the row was in view in the last frame.
    fn shows(&self, row: usize) -> bool {
        let place = self.list.bounds_for_item(row);
        place.is_some_and(|place| place.intersects(&self.list.viewport_bounds()))
    }

    /// Scrolls to the row, as little as that takes.
    fn reveal(&mut self, row: usize) {
        self.list.scroll_to_reveal_item(row);
        self.wanted = Some(row);
    }

    /// Scrolls again to a row that is not in view yet, because rows above it
    /// turned out higher than they were taken for. Returns whether the next
    /// frame has to look.
    fn approach(&mut self) -> bool {
        let has_room = self.list.viewport_bounds().size.height > px(0.);
        let is_exact = self.rows.iter().all(|(_, text)| text.is_none());
        let wanted = (self.wanted.take()).filter(|row| has_room && !is_exact && !self.shows(*row));
        if let Some(row) = wanted {
            self.reveal(row);
        }
        wanted.is_some()
    }
}

/// Whether the whole label is shown, on several lines if need be.
fn wraps(node: &TreeNode) -> bool {
    matches!(
        node.kind,
        Some(RowKind::Message | RowKind::Retry | RowKind::Output)
    )
}

/// What a press on the row does. A second press opens what the row stands
/// for. Folders open and close, except a build target, whose own marker does
/// that because the row is chosen to build it.
fn pressed(node: &TreeNode, twice: bool) -> ViewEvent {
    let id = node.id.clone();
    let opens = match node.kind {
        Some(RowKind::Target) => true,
        Some(RowKind::Module | RowKind::TestModule) => twice,
        _ => !node.is_folder,
    };
    if !opens {
        ViewEvent::TreeToggle(id)
    } else if twice || node.kind == Some(RowKind::Retry) {
        ViewEvent::TreeActivate(id)
    } else if node.previews {
        ViewEvent::TreePreview(id)
    } else {
        ViewEvent::TreeSelect(id)
    }
}

/// The icon of a row and its colour.
fn icon(node: &TreeNode, cx: &App) -> Option<Icon> {
    let (name, color) = match node.kind? {
        RowKind::Output | RowKind::Value => return None,
        kind @ RowKind::Name(name) => {
            let color = crate::views::name_color(name, cx);
            let icon = crate::views::row_icon(kind);
            return Some(icon.text_color(color.unwrap_or(text_muted().into())));
        }
        RowKind::Folder if node.expanded => (IconName::FolderOpen, Tone::Muted),
        RowKind::Folder => (IconName::Folder, Tone::Muted),
        RowKind::File => file_icon(&node.label),
        RowKind::Package => (IconName::Package, Tone::Warning),
        RowKind::Target => (IconName::Target, Tone::Muted),
        RowKind::TestModule => (IconName::FlaskConical, Tone::Muted),
        kind => return Some(crate::views::row_icon(kind)),
    };
    Some(Icon::new(name).size(px(14.)).text_color(tone(color)))
}

/// The icon that tells what kind of file `name` is.
fn file_icon(name: &str) -> (IconName, Tone) {
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    match extension.to_ascii_lowercase().as_str() {
        "rs" => (IconName::FileCode, Tone::Warning),
        "c" | "cc" | "cpp" | "h" | "hpp" | "py" | "js" | "ts" | "java" | "go" => {
            (IconName::FileCode, Tone::Info)
        }
        "toml" | "lock" | "yml" | "yaml" | "ini" | "cfg" | "conf" => {
            (IconName::FileCog, Tone::Muted)
        }
        "json" => (IconName::FileBraces, Tone::Muted),
        "md" | "txt" | "rst" | "adoc" => (IconName::FileText, Tone::Info),
        "sh" | "bash" | "zsh" | "fish" => (IconName::FileTerminal, Tone::Success),
        "png" | "jpg" | "jpeg" | "gif" | "svg" | "ico" | "webp" => {
            (IconName::FileImage, Tone::Info)
        }
        _ => (IconName::File, Tone::Muted),
    }
}

impl Workbench {
    pub(super) fn render_tree(
        &mut self,
        prefix: String,
        target: ViewTarget,
        model: TreeModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let input = self.render_view_input(&prefix, &target, model.input.as_ref(), window, cx);
        let body = if model.roots.is_empty() {
            self.hint(&prefix, &model.empty_hint)
        } else {
            self.render_tree_rows(prefix, target, model, window, cx)
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(input)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_tree_rows(
        &mut self,
        prefix: String,
        target: ViewTarget,
        mut model: TreeModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (selected, follows) = (model.selected.take(), model.follows);
        let several = model.roots.len() > 1;
        let rows = model.into_visible();
        self.follow_editor(&prefix, selected.as_ref(), follows, &rows, window, cx);
        let drawn = self.drawn_tree(&prefix, cx);
        let (state, focus) = (drawn.list.clone(), drawn.focus.clone());
        let tree = Rc::new(Tree {
            context: match &target {
                ViewTarget::View(view) => Some(MenuContext::TreeNode(view.clone())),
                ViewTarget::Document(_) => None,
            },
            target,
            selected,
            focused: focus.is_focused(window),
            has_folders: rows.iter().any(|(_, node)| node.is_folder),
            several,
            prefix,
            rows,
        });
        div()
            .id(eid(format!("{}.tree", tree.prefix)))
            .size_full()
            .track_focus(&focus)
            .on_key_down(cx.listener({
                let tree = tree.clone();
                move |this, event: &KeyDownEvent, window, cx| {
                    this.tree_key(&tree, event, window, cx);
                }
            }))
            .child(
                list(
                    state.clone(),
                    cx.processor(move |this, row: usize, _, cx| this.tree_row(&tree, row, cx)),
                )
                .size_full()
                .py_1(),
            )
            .vertical_scrollbar(&state)
            .into_any_element()
    }

    /// What the tree named `prefix` keeps.
    pub(in crate::workbench) fn drawn_tree(
        &mut self,
        prefix: &str,
        cx: &mut Context<Self>,
    ) -> &mut DrawnTree {
        (self.trees.entry(prefix.to_owned())).or_insert_with(|| DrawnTree::new(cx.focus_handle()))
    }

    /// The table or tree that has the keyboard and keeps it when a document
    /// opens or its caret moves.
    pub(in crate::workbench) fn list_with_keyboard(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<FocusHandle> {
        self.focused_component_table(window, cx).or_else(|| {
            let mut trees = self.trees.values();
            let focused = trees.find(|tree| tree.focus.is_focused(window))?;
            self.tree_keeps_keyboard.then(|| focused.focus.clone())
        })
    }

    fn tree_row(&self, tree: &Rc<Tree>, row: usize, cx: &mut Context<Self>) -> AnyElement {
        let (depth, node) = &tree.rows[row];
        let id = format!("{}.node.{}", tree.prefix, node.id);
        let selected = tree.selected.as_ref() == Some(&node.id);
        let wraps = wraps(node);
        let indent = INDENT * *depth as f32;
        let hovered = SharedString::from(id.clone());
        div()
            .id(eid(id.clone()))
            .group(hovered.clone())
            .relative()
            .w_full()
            .flex()
            .gap_1()
            .pr_2()
            .map(|row| {
                if wraps {
                    // Deep explanations give up indentation, not text.
                    row.min_h(px(TREE_ROW_HEIGHT))
                        .items_start()
                        .pl(px(6.))
                        .child(div().w(px(indent)))
                } else {
                    row.h(px(TREE_ROW_HEIGHT))
                        .items_center()
                        .pl(px(6. + indent))
                }
            })
            .map(|row| match (selected, tree.focused) {
                (true, true) => row.bg(selection()).text_color(selection_text()),
                (true, false) => row.bg(quiet_selection()),
                (false, _) => row.hover(|style| style.bg(hover())),
            })
            .when(
                tree.several && node.kind == Some(RowKind::Project { active: true }),
                |row| {
                    let bar = div().absolute().left_0().top_0().bottom_0().w(px(3.));
                    row.child(bar.bg(accent()))
                },
            )
            .on_click(cx.listener({
                let tree = tree.clone();
                move |this, event: &ClickEvent, window, cx| {
                    let (_, node) = &tree.rows[row];
                    this.drawn_tree(&tree.prefix, cx).clicked = Some(node.id.clone());
                    let twice = event.click_count() > 1;
                    this.tree_event(&tree, pressed(node, twice), twice, window, cx);
                }
            }))
            .when_some(tree.context.clone(), |row, context| {
                let (tree, node) = (tree.clone(), node.id.clone());
                row.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        let focus = this.drawn_tree(&tree.prefix, cx).focus.clone();
                        focus.focus(window, cx);
                        let select = ViewEvent::TreeSelect(node.clone());
                        this.right_clicked(context.clone(), select, event.position, window, cx);
                    }),
                )
            })
            // A tooltip would cover the open menu of the row.
            .when(
                (node.title.is_some() || node.mark.is_some()) && self.menu.is_none(),
                |row| {
                    let shown = format!("{id}.tooltip");
                    row.tooltip(probed_tooltip(node.display_label(), shown, &self.frame))
                },
            )
            // A wrapped label uses the room of the marker it never has.
            .when(tree.has_folders && !wraps, |row| {
                row.child(self.tree_marker(tree, &id, node, cx))
            })
            .children(
                node.check
                    .map(|check| self.tree_checkbox(tree, &id, node, check, cx)),
            )
            .children(icon(node, cx).map(|icon| {
                div()
                    .h(px(TREE_ROW_HEIGHT))
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(icon)
            }))
            .child(self.tree_label(*depth, node, cx))
            .children(node.severity.and_then(|severity| {
                severity_mark(severity, format!("{id}.severity"), &self.frame)
            }))
            .children(node.mark.filter(|mark| !mark.sign.is_empty()).map(|mark| {
                div()
                    .flex_none()
                    .w(px(12.))
                    .text_center()
                    .text_color(tone(mark.tone))
                    .child(mark.sign)
            }))
            .when(!node.actions.is_empty(), |row| {
                let buttons = (node.actions.iter())
                    .map(|action| self.tree_action(tree, &id, node, action, cx));
                let behind = match (selected, tree.focused) {
                    (true, true) => selection(),
                    (true, false) => quiet_selection(),
                    (false, _) => hover(),
                };
                // On top of the text, which has the whole row otherwise.
                row.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right(px(22.))
                        .flex()
                        .items_center()
                        .bg(surface().blend(behind))
                        .when(!selected, |buttons| {
                            buttons
                                .invisible()
                                .group_hover(hovered, |style| style.visible())
                        })
                        .children(buttons),
                )
            })
            .child(
                Probe::new(id, Role::TreeItem, node.display_label())
                    .selected(selected)
                    .focused(selected && tree.focused)
                    .value(match (node.is_folder, node.expanded) {
                        (true, true) => "expanded",
                        (true, false) => "collapsed",
                        (false, _) => "leaf",
                    })
                    .element(&self.frame),
            )
            .into_any_element()
    }

    /// The place at the start of a row for the sign of an open or closed
    /// folder. In a build target it is a button of its own.
    fn tree_marker(
        &self,
        tree: &Rc<Tree>,
        id: &str,
        node: &TreeNode,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("{id}.disclosure");
        let name = if node.expanded {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        let marker = div()
            .id(eid(id.clone()))
            .relative()
            .flex_none()
            .size(px(14.));
        if !node.is_folder {
            return marker.into_any_element();
        }
        marker
            .child(Icon::new(name).size(px(14.)).text_color(text_muted()))
            .when(node.kind == Some(RowKind::Target), |marker| {
                let (tree, node) = (tree.clone(), node.id.clone());
                marker
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        let event = ViewEvent::TreeToggle(node.clone());
                        this.tree_event(&tree, event, false, window, cx);
                    }))
                    .child(Probe::new(id, Role::Button, "Toggle modules").element(&self.frame))
            })
            .into_any_element()
    }

    fn tree_checkbox(
        &self,
        tree: &Rc<Tree>,
        id: &str,
        node: &TreeNode,
        check: Staged,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = format!("{id}.check");
        let (tree, node_id) = (tree.clone(), node.id.clone());
        div()
            .relative()
            .flex_none()
            .block_mouse_except_scroll()
            .child(
                Checkbox::new(eid(id.clone()))
                    .xsmall()
                    .checked(check == Staged::Yes)
                    .indeterminate(check == Staged::Partly)
                    .on_change(cx.listener({
                        let id = id.clone();
                        move |this, _: &bool, window, cx| {
                            cx.stop_propagation();
                            this.activated(&id);
                            let event = ViewEvent::TreeCheck(node_id.clone());
                            this.tree_event(&tree, event, false, window, cx);
                        }
                    })),
            )
            .child(
                Probe::new(id, Role::Button, node.display_label())
                    .value(match check {
                        Staged::No => "off",
                        Staged::Partly => "partly",
                        Staged::Yes => "on",
                    })
                    .element(&self.frame),
            )
    }

    /// The label in the colour of the row's state, and the detail in the space
    /// that the label leaves.
    fn tree_label(&self, depth: usize, node: &TreeNode, cx: &mut Context<Self>) -> AnyElement {
        if wraps(node) {
            return div()
                .flex_1()
                .min_w(px(WRAPPED_LABEL_WIDTH))
                .line_height(px(TREE_ROW_HEIGHT))
                .when(node.kind == Some(RowKind::Output), |label| {
                    label.font_family(cx.theme().mono_font_family.clone())
                })
                .child(node.label.clone())
                .into_any_element();
        }
        let color = match (node.severity, node.mark) {
            (Some(Severity::Error), _) => Some(Tone::Error),
            (_, mark) => mark.map(|mark| mark.tone),
        };
        // The state of a value is about the value, not about its name.
        let (color, detail_color) = match node.kind {
            Some(RowKind::Value) => (Some(Tone::Info), color.unwrap_or(Tone::Normal)),
            _ => (color, Tone::Muted),
        };
        let heading = depth == 0
            && matches!(
                node.kind,
                Some(RowKind::Project { .. } | RowKind::Repository | RowKind::Review)
            );
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .gap_2()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(heading, |label| label.font_weight(gpui::FontWeight::BOLD))
                    .when_some(color, |label, color| label.text_color(tone(color)))
                    .child(node.label.clone()),
            )
            .children(node.detail.clone().map(|detail| {
                // The end of a folder says most, and the start of code.
                let is_code = matches!(node.kind, Some(RowKind::Name(_) | RowKind::Value));
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .map(|part| {
                        if is_code {
                            part.text_ellipsis()
                        } else {
                            part.text_ellipsis_start()
                        }
                    })
                    .text_color(tone(detail_color))
                    .child(detail)
            }))
            .into_any_element()
    }

    /// A button of a row, which chooses the row before it runs the command.
    fn tree_action(
        &self,
        tree: &Rc<Tree>,
        id: &str,
        node: &TreeNode,
        action: &RowAction,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let icon = toolbar::icon_named(action.icon).unwrap_or(IconName::CircleQuestionMark);
        let control = format!("{id}.{}", action.command);
        let (tree, node, command, args) = (
            tree.clone(),
            node.id.clone(),
            action.command.clone(),
            action.args.clone(),
        );
        self.icon_button(control, icon, action.title, cx, move |this, window, cx| {
            let select = ViewEvent::TreeSelect(node.clone());
            if this.tree_event(&tree, select, false, window, cx) {
                this.execute(&command, args.as_ref(), window, cx);
            }
        })
    }

    /// Reports `event` to the provider of the tree and returns whether it was
    /// accepted. The keyboard stays in the tree, unless the event opens a
    /// document and `hands_over` is set.
    fn tree_event(
        &mut self,
        tree: &Tree,
        event: ViewEvent,
        hands_over: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let has_menu = (tree.context.as_ref()).filter(|context| {
            !(self.platform.contributions())
                .context_menu_items(context)
                .is_empty()
        });
        if let Some(context) = has_menu {
            self.menu_target = Some(context.clone());
        }
        let focus = self.drawn_tree(&tree.prefix, cx).focus.clone();
        let hands_over = hands_over && focus.is_focused(window);
        self.tree_keeps_keyboard = !hands_over;
        if hands_over {
            self.focus.focus(window, cx);
        }
        let activations = self.platform.shell().document_activations();
        let accepted = self.view_event(&tree.target, event, window, cx);
        // Without a document that takes it, the keyboard stays.
        if hands_over
            && self.platform.shell().document_activations() == activations
            && self.focus.is_focused(window)
        {
            focus.focus(window, cx);
        }
        accepted
    }

    /// Handles a key of the tree that has the keyboard.
    fn tree_key(
        &mut self,
        tree: &Tree,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let content = match &tree.target {
            ViewTarget::View(view) => self.platform.view_content(view),
            ViewTarget::Document(document) => self.platform.document_content(*document),
        };
        let Some(ViewContent::Tree(model)) = content else {
            return;
        };
        let rows = model.visible();
        let at = (model.selected.as_ref())
            .and_then(|id| rows.iter().position(|(_, node)| &node.id == id));
        let last = rows.len().saturating_sub(1);
        let page = {
            let view = self.drawn_tree(&tree.prefix, cx).list.viewport_bounds();
            ((f32::from(view.size.height) / TREE_ROW_HEIGHT) as usize)
                .saturating_sub(1)
                .max(1)
        };
        let current = at.map(|at| rows[at]);
        let chord = chord_text(&event.keystroke);
        let to = match chord.as_str() {
            "up" => at.map_or(last, |at| at.saturating_sub(1)),
            "down" => at.map_or(0, |at| (at + 1).min(last)),
            "pageup" => at.unwrap_or(0).saturating_sub(page),
            "pagedown" => (at.unwrap_or(0) + page).min(last),
            "home" => 0,
            "end" => last,
            // To the first row of an open folder, or else to the row above
            // that holds this one.
            "right" if current.is_some_and(|(_, node)| node.is_folder && node.expanded) => {
                (at.unwrap_or(0) + 1).min(last)
            }
            "left" if current.is_some_and(|(_, node)| !(node.is_folder && node.expanded)) => {
                let (at, depth) = (at.unwrap_or(0), current.map_or(0, |(depth, _)| depth));
                (rows[..at].iter().rposition(|(above, _)| *above < depth)).unwrap_or(at)
            }
            _ => {
                let event = match (chord.as_str(), current) {
                    ("escape", _) => {
                        self.focus.focus(window, cx);
                        self.platform
                            .shell_mut()
                            .request_focus(FocusTarget::DocumentEditor);
                        self.after_change(window, cx);
                        cx.stop_propagation();
                        return;
                    }
                    ("left" | "right", Some((_, node))) if node.is_folder => {
                        ViewEvent::TreeToggle(node.id.clone())
                    }
                    ("enter", Some((_, node))) => pressed(node, true),
                    ("space", Some((_, node))) if node.check.is_some() => {
                        ViewEvent::TreeCheck(node.id.clone())
                    }
                    ("space", Some((_, node))) if node.previews => {
                        ViewEvent::TreePreview(node.id.clone())
                    }
                    _ => {
                        if let Some(context) = &tree.context
                            && self.tree_menu_key(context, &chord, window, cx)
                        {
                            cx.stop_propagation();
                        }
                        return;
                    }
                };
                cx.stop_propagation();
                self.tree_event(tree, event, chord == "enter", window, cx);
                return;
            }
        };
        let node = rows[to].1.id.clone();
        cx.stop_propagation();
        self.drawn_tree(&tree.prefix, cx).reveal(to);
        self.tree_event(tree, ViewEvent::TreeSelect(node), false, window, cx);
    }

    /// The context menu of the rows of the docked tree that has the keyboard.
    /// Its keys go before the shortcuts of the window.
    pub(in crate::workbench) fn focused_tree_menu(&self, window: &Window) -> Option<MenuContext> {
        let (prefix, _) = (self.trees.iter()).find(|(_, tree)| tree.focus.is_focused(window))?;
        let view = ViewId::new(prefix.strip_prefix("view.")?).ok()?;
        Some(MenuContext::TreeNode(view))
    }

    /// Runs the item of a tree's context menu that has the key `chord`, and
    /// returns whether there is one.
    pub(in crate::workbench) fn tree_menu_key(
        &mut self,
        context: &MenuContext,
        chord: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let item = (self
            .platform
            .contributions()
            .context_menu_items(context)
            .into_iter())
        .find(|item| item.key.as_ref().is_some_and(|key| key.as_str() == chord))
        .map(|item| (item.command.clone(), item.args.clone()));
        let Some((command, args)) = item else {
            return false;
        };
        self.execute(&command, args.as_ref(), window, cx);
        true
    }

    /// Prepares the tree named `prefix` for drawing `rows`. In a tree that
    /// follows the editor, a change of the selection or of what it follows brings
    /// the selected node into view, and so does showing the tree again after other
    /// views. Having no selected node is a place to move from.
    fn follow_editor(
        &mut self,
        prefix: &str,
        selected: Option<&String>,
        follows: Option<Followed>,
        rows: &[(usize, TreeNode)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let frame = self.frame.borrow().frame;
        let tree = self.drawn_tree(prefix, cx);
        let was_shown = tree.row.is_some_and(|row| tree.shows(row));
        let clicked = (tree.clicked.as_ref())
            .and_then(|clicked| tree.rows.iter().position(|(node, _)| node == clicked));
        let clicked_shown = clicked.is_some_and(|row| tree.shows(row));
        tree.show(rows);
        let mut goes_on = tree.approach();
        if tree.drawn.replace(frame) != Some(frame - 1) {
            (tree.followed, tree.clicked) = (None, None);
            // A scroll uses the area measured in the frame before it.
            goes_on |= follows.is_some();
        } else {
            let followed = follows.map(|follows| (selected.cloned(), follows));
            let selected = selected.filter(|_| follows.is_some());
            let row = selected.and_then(|id| rows.iter().position(|(_, node)| node.id == *id));
            if tree.followed != followed {
                let clicked = tree.clicked.take();
                if let Some(row) = row
                    // Moving a row the user just clicked would put another row
                    // under the second click of a double click. The click may be
                    // an old one that left the caret in place, so look again.
                    && !(clicked.as_ref() == selected && clicked_shown)
                {
                    tree.reveal(row);
                }
                tree.followed = followed;
            } else if let Some(row) = row.filter(|row| was_shown && tree.row != Some(*row)) {
                // A node in view stays there when rows above it come and go.
                tree.reveal(row);
            }
            tree.row = row;
        }
        if goes_on {
            let workbench = cx.weak_entity();
            window.defer(cx, move |_, cx| {
                let _ = workbench.update(cx, |_, cx| cx.notify());
            });
        }
    }
}
