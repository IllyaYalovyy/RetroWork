//! Trees: files, packages, changes, symbols and results. Only the rows in view
//! are drawn, however many there are.
//!
//! A press in a tree gives it the keyboard. The arrow keys then move its
//! selection, Enter opens the selected row, Space presses its checkbox or
//! shows its file without leaving the tree, and Escape goes back to the
//! document. Other keys run the items of the tree's context menu that name
//! them. Letters look for a row: the tree then shows only those that have them,
//! with the rows that lead there, until Escape or until something is opened.

use super::carry::{Carried, CarriedRow};
use super::*;
use gpui::{
    Bounds, HighlightStyle, ListAlignment, ListState, StrikethroughStyle, StyledText,
    component::{checkbox::Checkbox, scroll::ScrollableElement as _},
    list,
};
use retrowork_platform::{
    CodeLine, MenuContext, QuestionModel, RowAction, RowKind, TreeNode, changes::Staged, counted,
    nodes_to, typed_letters,
};

/// Height of a row whose label does not wrap.
pub(super) const TREE_ROW_HEIGHT: f32 = 22.;
/// How much further to the right each level starts.
const INDENT: f32 = 14.;
/// The narrowest a wrapped label gets, so that a few words fit on each line
/// however deep its row is.
const WRAPPED_LABEL_WIDTH: f32 = 120.;
/// How far beyond the view the heights of rows are known.
const MEASURED_BEYOND: f32 = 200.;
/// How many frames may scroll to a row until it is in view.
const MOST_LOOKS: u8 = 8;
/// The room for the number of a line of code.
const LINE_NUMBER_WIDTH: f32 = 38.;
/// How much of its colour is behind a marked part of a line of code.
const MARK_OPACITY: f32 = 0.25;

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
    /// What the user typed to find a row.
    typed: String,
    /// Whether rows may be missing that are still being read.
    busy: bool,
    /// Whether the pointer can carry files and folders into another folder.
    moves_files: bool,
}

impl Tree {
    /// Whether the user looks for a row and `node` has what they typed.
    fn is_match(&self, node: &TreeNode) -> bool {
        !self.typed.is_empty() && typed_letters(&node.label, &self.typed).is_some()
    }
}

/// What a tree keeps from one frame to the next.
pub(in crate::workbench) struct DrawnTree {
    /// Where the rows are.
    list: ListState,
    /// What tells the rows apart: the node, and the text of one that is as high as
    /// its text needs.
    rows: Vec<(String, Option<String>)>,
    /// The rows that the last frame had in view.
    in_view: Range<usize>,
    /// The width for which the list last took over heights for the rows that it
    /// did not draw. `None` after rows came.
    guessed_for: Option<Pixels>,
    /// A node that has to come into view, and how many more frames may look for
    /// it.
    wanted: Option<(String, u8)>,
    /// Where the tree keeps the keyboard.
    pub(in crate::workbench) focus: FocusHandle,
    /// What the user typed to find a row, as long as the tree has the keyboard.
    typed: String,
    /// The node found with that. It is shown as the selected one, and becomes it
    /// as soon as the user does something with it.
    found: Option<String>,
    /// The last frame that drew the tree.
    drawn: Option<u64>,
    /// The selected node, if any, and what it followed in the last frame of a
    /// tree that follows the editor.
    followed: Option<(Option<String>, Followed)>,
    /// The row of that node.
    row: Option<usize>,
    /// The node clicked last, until the editor moves.
    clicked: Option<String>,
    /// Enter was pressed in this field above the tree, whose rows were not there
    /// yet. The tree gets the keyboard with them if the field still has it.
    awaited_in: Option<FocusHandle>,
}

impl DrawnTree {
    fn new(focus: FocusHandle) -> Self {
        Self {
            list: ListState::new(0, ListAlignment::Top, px(MEASURED_BEYOND)),
            rows: Vec::new(),
            in_view: 0..0,
            guessed_for: None,
            wanted: None,
            focus,
            typed: String::new(),
            found: None,
            drawn: None,
            followed: None,
            row: None,
            clicked: None,
            awaited_in: None,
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
        self.guessed_for = None;
        let new = new.iter().map(|(_, node)| (node.id.clone(), text(node)));
        self.rows.splice(old, new);
    }

    /// The rows to draw, and the node to show as selected. While the user looks
    /// for a row, only those that have what they typed are left, with the rows
    /// that lead to them. One that starts with it is found first.
    fn rows_of(&mut self, mut model: TreeModel) -> (Vec<(usize, TreeNode)>, Option<String>) {
        let selected = model.selected.take();
        let before = self.found.take();
        if self.typed.is_empty() {
            return (model.into_visible(), selected);
        }
        let rows = model.into_narrowed(&self.typed);
        let matches: Vec<_> = (rows.iter())
            .filter_map(|(_, node)| {
                let letters = typed_letters(&node.label, &self.typed)?;
                Some((&node.id, letters.start == 0))
            })
            .collect();
        let any_starts = matches.iter().any(|(_, starts)| *starts);
        let best = || (matches.iter()).filter(|(_, starts)| *starts == any_starts);
        let found = (matches.iter().find(|(id, _)| Some(*id) == before.as_ref()))
            .or_else(|| best().find(|(id, _)| Some(*id) == selected.as_ref()))
            .or_else(|| best().next())
            .map(|(id, _)| (*id).clone());
        if let Some(found) = found.as_ref().filter(|_| found != before) {
            self.want(found.clone());
        }
        self.found.clone_from(&found);
        (rows, found)
    }

    /// Adds `letter` to what the user typed, or takes the last one away.
    fn type_letter(&mut self, letter: Option<&str>) {
        match letter {
            Some(letter) => self.typed.push_str(letter),
            None => drop(self.typed.pop()),
        }
        if let Some(shown) = self.found.clone() {
            self.want(shown);
        }
    }

    /// Takes note that the user chose the row of `node` while they look for one.
    fn choose(&mut self, node: &str) {
        if !self.typed.is_empty() {
            self.found = Some(node.to_owned());
        }
    }

    /// Has the next frame bring the row of `node` into view.
    fn want(&mut self, node: String) {
        self.wanted = Some((node, MOST_LOOKS));
    }

    /// The row of `node` in the last frame, or in this one after [`Self::show`].
    fn row_of(&self, node: &str) -> Option<usize> {
        self.rows.iter().position(|(id, _)| id == node)
    }

    /// Scrolls to the wanted row, as little as that takes.
    fn approach(&mut self) {
        if let Some((wanted, _)) = &self.wanted
            && let Some(row) = self.row_of(wanted)
        {
            self.guess_heights();
            self.list.scroll_to_reveal_item(row);
        }
    }

    /// Lets every row that was not drawn yet count as one that does not wrap. The
    /// list forgets that when its width changes.
    fn guess_heights(&mut self) {
        let width = self.list.viewport_bounds().size.width;
        if self.guessed_for.replace(width) != Some(width) {
            self.list = (self.list.clone()).with_uniform_item_height(px(TREE_ROW_HEIGHT));
        }
    }

    /// Takes note of what is in view after the list was laid out. Returns whether
    /// another frame has to scroll to the wanted row: rows above it can turn out
    /// higher than they were taken for, and the view can have got lower.
    fn laid_out(&mut self) -> bool {
        let view = self.list.viewport_bounds();
        let first = self.list.logical_scroll_top().item_ix;
        let place = |row| self.list.bounds_for_item(row);
        let count = (first..self.rows.len())
            .take_while(|row| place(*row).is_some_and(|place| place.top() < view.bottom()))
            .count();
        self.in_view = first..first + count;
        self.wanted = self.wanted.take().and_then(|(wanted, looks)| {
            let place = place(self.row_of(&wanted)?);
            let is_there = place.is_some_and(|place| {
                let whole = place.size.height.min(view.size.height);
                place.intersect(&view).size.height > whole - gpui::px(1.)
            });
            (!is_there && looks > 0).then(|| (wanted, looks - 1))
        });
        self.guess_heights();
        self.wanted.is_some()
    }
}

/// Whether the whole label is shown, on several lines if need be.
fn wraps(node: &TreeNode) -> bool {
    matches!(
        node.kind,
        Some(RowKind::Message | RowKind::Retry | RowKind::Output)
    ) || (node.code.as_ref()).is_some_and(|code| code.is_annotated)
}

/// The character that `key` types into the search of a tree.
fn typed_letter(key: &Keystroke) -> Option<&str> {
    let held = &key.modifiers;
    let types = !held.control && !held.alt && !held.platform;
    (key.key_char.as_deref())
        .filter(|letter| types && !letter.trim().is_empty())
        .filter(|letter| !letter.chars().any(char::is_control))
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

/// A line of code with its marks: what was found, or was put into the line, has a
/// coloured ground. With a text to replace it, it is struck out and that text
/// follows it.
fn marked_code(line: &str, code: &CodeLine) -> StyledText {
    let ground = |color: Tone| HighlightStyle {
        background_color: Some(gpui::Hsla::from(tone(color)).opacity(MARK_OPACITY)),
        ..HighlightStyle::default()
    };
    let struck = HighlightStyle {
        strikethrough: Some(StrikethroughStyle {
            thickness: gpui::px(1.),
            color: None,
        }),
        ..ground(Tone::Error)
    };
    let (mut shown, mut styles, mut copied) = (String::new(), Vec::new(), 0);
    for mark in &code.marks {
        let Some(found) = line
            .get(mark.range.clone())
            .filter(|_| mark.range.start >= copied)
        else {
            continue;
        };
        shown.push_str(&line[copied..mark.range.start]);
        copied = mark.range.end;
        let style = match mark.replacement {
            Some(_) => struck,
            None if code.is_annotated => ground(Tone::Info),
            None => ground(Tone::Warning),
        };
        for (text, style) in [
            (Some(found), style),
            (mark.replacement.as_deref(), ground(Tone::Success)),
        ] {
            let start = shown.len();
            shown.push_str(text.unwrap_or_default());
            if shown.len() > start {
                styles.push((start..shown.len(), style));
            }
        }
    }
    shown.push_str(&line[copied..]);
    StyledText::new(shown).with_highlights(styles)
}

impl Workbench {
    pub(super) fn render_tree(
        &mut self,
        prefix: String,
        target: ViewTarget,
        mut model: TreeModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let question = (model.question.take())
            .map(|question| self.render_question(&prefix, &target, question, cx));
        let bar =
            (model.bar.take()).map(|bar| self.render_list_bar(&prefix, &target, bar, window, cx));
        let input = self.render_view_input(&prefix, &target, model.input.as_ref(), window, cx);
        let buttons = self.form_buttons(&prefix, &target, &model.actions, cx);
        let body = self.render_tree_rows(prefix, target, model, window, cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(question)
            .children(bar)
            .children(input)
            .child(div().flex_1().min_h_0().child(body))
            .when(!buttons.is_empty(), |tree| {
                let buttons = div().flex().flex_col().items_start().children(buttons);
                tree.child(buttons.flex_none().gap_1().p_2())
            })
            .into_any_element()
    }

    /// The question with its answers below it. Both take as many rows as they need in a
    /// narrow dock.
    fn render_question(
        &self,
        prefix: &str,
        target: &ViewTarget,
        question: QuestionModel,
        cx: &mut Context<Self>,
    ) -> Div {
        let answers = self.form_buttons(prefix, target, &question.answers, cx);
        let id = format!("{prefix}.question");
        let probe = Probe::new(id, Role::Text, question.text.clone());
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_1p5()
            .p_2()
            .bg(chrome())
            .border_b_1()
            .border_color(border_light())
            .child(
                div()
                    .relative()
                    .child(question.text)
                    .child(probe.element(&self.frame)),
            )
            .child(div().flex().flex_wrap().gap_1().children(answers))
    }

    /// The rows, or the reason why there are none. A tree can have the keyboard
    /// before its rows are there.
    fn render_tree_rows(
        &mut self,
        prefix: String,
        target: ViewTarget,
        mut model: TreeModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let empty_hint = std::mem::take(&mut model.empty_hint);
        let (several, follows, busy) = (model.roots.len() > 1, model.follows, model.busy);
        let moves_files = model.moves_files;
        let drawn = self.drawn_tree(&prefix, cx);
        let (typed, (rows, selected)) = (drawn.typed.clone(), drawn.rows_of(model));
        let follows = follows.filter(|_| typed.is_empty());
        self.follow_editor(&prefix, selected.as_ref(), follows, &rows, cx);
        let drawn = self.drawn_tree(&prefix, cx);
        let (state, focus) = (drawn.list.clone(), drawn.focus.clone());
        let focus = focus.tab_stop(self.dialog_view && !rows.is_empty());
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
            typed,
            busy,
            moves_files,
            prefix,
            rows,
        });
        let search = self.tree_search_strip(&tree);
        let is_empty = tree.rows.is_empty() && tree.typed.is_empty();
        let hint = is_empty.then(|| self.hint(&tree.prefix, &empty_hint));
        let laid_out = cx.processor({
            let prefix = tree.prefix.clone();
            move |this, _: Bounds<Pixels>, window, cx| {
                if this.drawn_tree(&prefix, cx).laid_out() {
                    let workbench = cx.weak_entity();
                    window.defer(cx, move |_, cx| {
                        let _ = workbench.update(cx, |_, cx| cx.notify());
                    });
                }
            }
        });
        div()
            .id(eid(format!("{}.tree", tree.prefix)))
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&focus)
            .on_key_down(cx.listener({
                let tree = tree.clone();
                move |this, event: &KeyDownEvent, window, cx| {
                    this.tree_key(&tree, event, window, cx);
                }
            }))
            .child(hint.unwrap_or_else(|| {
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .py_1()
                    .child(
                        list(
                            state.clone(),
                            cx.processor(move |this, row: usize, _, cx| {
                                this.tree_row(&tree, row, cx)
                            }),
                        )
                        .size_full(),
                    )
                    // After the rows and before the scroll bar.
                    .child(canvas(laid_out, |_, (), _, _| {}).absolute().size_0())
                    .vertical_scrollbar(&state)
                    .into_any_element()
            }))
            .children(search)
            .into_any_element()
    }

    /// A line below the rows with what the user typed to find one, and how many
    /// rows have it.
    fn tree_search_strip(&self, tree: &Tree) -> Option<AnyElement> {
        if tree.typed.is_empty() {
            return None;
        }
        let count = tree.rows.iter().filter(|(_, node)| tree.is_match(node));
        let (count, color) = match (count.count(), tree.busy) {
            (0, true) => ("Reading…".to_owned(), Tone::Muted),
            (0, false) => ("No rows".to_owned(), Tone::Warning),
            (count, _) => (counted(count, "row"), Tone::Muted),
        };
        let id = format!("{}.typed", tree.prefix);
        let probe = Probe::new(id, Role::Text, count.clone()).value(tree.typed.clone());
        let strip = div()
            .relative()
            .flex_none()
            .h(px(TREE_ROW_HEIGHT + 4.))
            .px_2()
            .flex()
            .items_center()
            .gap_1()
            .border_t_1()
            .border_color(border())
            .bg(chrome())
            .child(
                Icon::new(IconName::Search)
                    .size(px(14.))
                    .text_color(text_muted()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(tree.typed.clone()),
            )
            .child(div().flex_none().text_color(tone(color)).child(count))
            .child(probe.element(&self.frame));
        Some(strip.into_any_element())
    }

    /// What the tree named `prefix` keeps.
    pub(in crate::workbench) fn drawn_tree(
        &mut self,
        prefix: &str,
        cx: &mut Context<Self>,
    ) -> &mut DrawnTree {
        (self.trees.entry(prefix.to_owned())).or_insert_with(|| DrawnTree::new(cx.focus_handle()))
    }

    /// Gives the keyboard to the tree named `prefix`, with its first row selected
    /// if none is. A tree without rows does not take it.
    pub(super) fn enter_tree(
        &mut self,
        prefix: &str,
        target: &ViewTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        let Some(model) = self.tree_model(target) else {
            return;
        };
        let (chosen, rows) = (model.selected.clone(), model.into_visible());
        let Some(first) = rows.iter().find(|(_, node)| !node.is_folder) else {
            return;
        };
        let first = first.1.id.clone();
        let drawn = self.drawn_tree(prefix, cx);
        drawn.focus.clone().focus(window, cx);
        drawn.want(chosen.clone().unwrap_or_else(|| first.clone()));
        if chosen.is_none() {
            self.tree_keeps_keyboard = true;
            self.view_event(target, ViewEvent::TreeSelect(first), window, cx);
        }
        cx.notify();
    }

    /// Gives the keyboard to the tree named `prefix` as soon as it has the rows
    /// that the bar above it asks for.
    pub(super) fn enter_tree_when_ready(
        &mut self,
        prefix: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        let focused = window.focused(cx);
        self.drawn_tree(prefix, cx).awaited_in = focused;
        cx.notify();
    }

    /// Does what [`Self::enter_tree_when_ready`] was asked for, unless the bar is
    /// `busy` or the user went elsewhere.
    pub(super) fn enter_awaited_tree(
        &mut self,
        prefix: &str,
        target: &ViewTarget,
        busy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let drawn = self.drawn_tree(prefix, cx);
        let field = drawn
            .awaited_in
            .take_if(|field| !busy || !field.is_focused(window));
        if field.is_none_or(|field| !field.is_focused(window)) {
            return;
        }
        let (workbench, prefix, target) = (cx.weak_entity(), prefix.to_owned(), target.clone());
        window.defer(cx, move |window, cx| {
            let _ = workbench.update(cx, |this, cx| {
                this.enter_tree(&prefix, &target, window, cx);
            });
        });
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
        let marked = node.mark.map(|mark| mark.meaning);
        let needs_words = marked.is_some() && marked != node.detail.as_deref();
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
                    let drawn = this.drawn_tree(&tree.prefix, cx);
                    drawn.clicked = Some(node.id.clone());
                    drawn.choose(&node.id);
                    let twice = event.click_count() > 1;
                    this.tree_event(&tree, pressed(node, twice), twice, window, cx);
                }
            }))
            .when_some(tree.context.clone(), |row, context| {
                let (tree, node) = (tree.clone(), node.id.clone());
                row.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        let drawn = this.drawn_tree(&tree.prefix, cx);
                        drawn.choose(&node);
                        drawn.focus.clone().focus(window, cx);
                        let select = ViewEvent::TreeSelect(node.clone());
                        this.right_clicked(context.clone(), select, event.position, window, cx);
                    }),
                )
            })
            .when(tree.moves_files, |row| {
                let is_project = matches!(node.kind, Some(RowKind::Project { .. }));
                let is_folder = node.kind == Some(RowKind::Folder);
                let (from, id) = (tree.target.clone(), node.id.clone());
                let row = row.when(is_folder || node.kind == Some(RowKind::File), |row| {
                    let carried = CarriedRow {
                        tree: from.clone(),
                        node: id.clone(),
                    };
                    Self::carried(row, carried, Carried::Row, &node.label, cx)
                });
                row.when(is_folder || is_project, |row| {
                    Self::takes_rows(row, from, id, cx)
                })
            })
            // A tooltip would cover the open menu of the row.
            .when(
                (node.title.is_some() || needs_words) && self.menu.is_none(),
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
            .child(self.tree_label(tree, *depth, node, cx))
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
    /// that the label leaves. What the user typed stands out in it.
    fn tree_label(
        &self,
        tree: &Tree,
        depth: usize,
        node: &TreeNode,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let letters = typed_letters(&node.label, &tree.typed).unwrap_or_default();
        let letters: Vec<_> = letters.collect();
        let name = super::super::palette::marked(&node.label, &letters);
        let wraps = wraps(node);
        if wraps && node.code.is_none() {
            return div()
                .flex_1()
                .min_w(px(WRAPPED_LABEL_WIDTH))
                .line_height(px(TREE_ROW_HEIGHT))
                .when(node.kind == Some(RowKind::Output), |label| {
                    label.font_family(cx.theme().mono_font_family.clone())
                })
                .child(name)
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
        if let Some(code) = &node.code {
            let text = if letters.is_empty() {
                marked_code(&node.label, code)
            } else {
                name
            };
            let number = div()
                .flex_none()
                .min_w(px(LINE_NUMBER_WIDTH))
                .text_right()
                .text_color(text_muted());
            let detail = node.detail.clone().map(|detail| {
                let detail = div().flex_none().max_w_1_2().truncate().child(detail);
                detail.text_color(tone(detail_color))
            });
            return div()
                .flex_1()
                .min_w_0()
                .flex()
                .gap_3()
                .line_height(px(TREE_ROW_HEIGHT))
                .font_family(cx.theme().mono_font_family.clone())
                .child(number.child(code.number.to_string()))
                .child(
                    div()
                        .min_w_0()
                        .when(!wraps, |label| label.truncate())
                        .when_some(color, |label, color| label.text_color(tone(color)))
                        .child(text),
                )
                .children(detail)
                .into_any_element();
        }
        // Details that every row has stand in a column of their own.
        let has_column = node.kind == Some(RowKind::Commit);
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
                    .when(has_column, |label| label.flex_1())
                    .when(heading, |label| label.font_weight(gpui::FontWeight::BOLD))
                    .when_some(color, |label, color| label.text_color(tone(color)))
                    .child(name),
            )
            .children(node.detail.clone().map(|detail| {
                // The end of a folder says most, and the start of anything else.
                let starts_well = matches!(
                    node.kind,
                    Some(RowKind::Name(_) | RowKind::Value | RowKind::Run(_))
                );
                div()
                    .min_w_0()
                    .map(|part| {
                        if has_column {
                            part.flex_none().max_w_1_2()
                        } else {
                            part.flex_1()
                        }
                    })
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .map(|part| {
                        if starts_well {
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
    /// document and `hands_over` is set. Whatever is opened shows up among all
    /// rows, which ends the search for one.
    fn tree_event(
        &mut self,
        tree: &Tree,
        event: ViewEvent,
        hands_over: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let ViewEvent::TreeActivate(node) | ViewEvent::TreeToggle(node) = &event
            && self.end_search(&tree.prefix, &tree.target, Some(node), window, cx)
            && matches!(event, ViewEvent::TreeToggle(_))
            && self.is_open(tree, node)
        {
            return true;
        }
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

    /// What the provider of the tree has to show now.
    fn tree_model(&self, target: &ViewTarget) -> Option<TreeModel> {
        let content = match target {
            ViewTarget::View(view) => self.platform.view_content(view),
            ViewTarget::Document(document) => self.platform.document_content(*document),
        };
        content?.into_tree()
    }

    /// Whether the rows below `node` are shown.
    fn is_open(&self, tree: &Tree, node: &str) -> bool {
        self.tree_model(&tree.target).is_some_and(|model| {
            let rows = model.visible();
            (rows.iter()).any(|(_, shown)| shown.id == node && shown.expanded)
        })
    }

    /// Shows all rows of the tree named `prefix` again after the user looked for
    /// one. `chosen`, or else the one they found, is selected then, and the
    /// folders above it are open. Returns whether they looked for any.
    fn end_search(
        &mut self,
        prefix: &str,
        target: &ViewTarget,
        chosen: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let model = self.tree_model(target).unwrap_or_default();
        let drawn = self.drawn_tree(prefix, cx);
        if std::mem::take(&mut drawn.typed).is_empty() {
            return false;
        }
        let found = drawn.found.take();
        if let Some(found) = chosen.map(str::to_owned).or(found) {
            drawn.want(found.clone());
            self.tree_keeps_keyboard = true;
            let route = nodes_to(&model.roots, &found);
            let above = &route[..route.len().saturating_sub(1)];
            let closed = above.iter().filter(|node| !node.expanded);
            let opened = closed.map(|node| ViewEvent::TreeToggle(node.id.clone()));
            for event in opened.chain([ViewEvent::TreeSelect(found)]) {
                self.view_event(target, event, window, cx);
            }
        } else if let Some(selected) = model.selected {
            drawn.want(selected);
        }
        let ended = ViewEvent::TreeSearch(String::new());
        self.view_event(target, ended, window, cx);
        cx.notify();
        true
    }

    /// Ends the search for a row in a tree that lost the keyboard. A menu or a
    /// dialog gives that back.
    pub(super) fn end_left_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_some() || self.dialog_open {
            return;
        }
        let Some((prefix, target)) = self.searched_tree() else {
            return;
        };
        let drawn = self.drawn_tree(&prefix, cx);
        if drawn.focus.is_focused(window) {
            return;
        }
        drawn.typed.clear();
        let workbench = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            let _ = workbench.update(cx, |this, cx| {
                let ended = ViewEvent::TreeSearch(String::new());
                this.view_event(&target, ended, window, cx);
            });
        });
    }

    /// Adds `letter` to what the user typed to find a row, or takes the last one
    /// away.
    fn search_tree(
        &mut self,
        tree: &Tree,
        letter: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let drawn = self.drawn_tree(&tree.prefix, cx);
        drawn.type_letter(letter);
        let changed = ViewEvent::TreeSearch(drawn.typed.clone());
        self.view_event(&tree.target, changed, window, cx);
        cx.stop_propagation();
        cx.notify();
    }

    /// The docked tree in which the user looks for a row, with its name.
    fn searched_tree(&self) -> Option<(String, ViewTarget)> {
        let (prefix, _) = (self.trees.iter()).find(|(_, tree)| !tree.typed.is_empty())?;
        let view = ViewId::new(prefix.strip_prefix("view.")?).ok()?;
        Some((prefix.clone(), ViewTarget::View(view)))
    }

    /// Selects the row that the user found by typing, for a menu that is about
    /// the selected one.
    pub(in crate::workbench) fn select_found_row(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((prefix, target)) = self.searched_tree()
            && let Some(found) = self.drawn_tree(&prefix, cx).found.clone()
        {
            self.view_event(&target, ViewEvent::TreeSelect(found), window, cx);
        }
    }

    /// Selects the row that the user found by typing among all rows again, for a
    /// command that acts on it.
    pub(in crate::workbench) fn settle_on_found_row(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((prefix, target)) = self.searched_tree() {
            self.end_search(&prefix, &target, None, window, cx);
        }
    }

    /// Handles a key of the tree that has the keyboard.
    fn tree_key(
        &mut self,
        tree: &Tree,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.tree_model(&tree.target) else {
            return;
        };
        let chord = chord_text(&event.keystroke);
        let letter = typed_letter(&event.keystroke);
        let drawn = self.drawn_tree(&tree.prefix, cx);
        let is_search = !drawn.typed.is_empty();
        if is_search && letter.is_some() {
            self.search_tree(tree, letter, window, cx);
            return;
        }
        if is_search && matches!(chord.as_str(), "escape" | "backspace") {
            if chord == "backspace" && drawn.typed.chars().count() > 1 {
                self.search_tree(tree, None, window, cx);
            } else {
                self.end_search(&tree.prefix, &tree.target, None, window, cx);
                cx.stop_propagation();
            }
            return;
        }
        let (rows, selected) = drawn.rows_of(model);
        let page = ((unscaled(drawn.list.viewport_bounds().size.height) / TREE_ROW_HEIGHT)
            as usize)
            .saturating_sub(1)
            .max(1);
        // While the user looks for a row, the keys go from match to match.
        let rows: Vec<_> = (rows.iter())
            .filter(|(_, node)| !is_search || typed_letters(&node.label, &drawn.typed).is_some())
            .collect();
        let at = selected.and_then(|id| rows.iter().position(|(_, node)| node.id == id));
        let last = rows.len().saturating_sub(1);
        let current = at.map(|at| rows[at]);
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
                let (at, depth) = (at.unwrap_or(0), current.map_or(0, |(depth, _)| *depth));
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
                        } else if letter.is_some() {
                            self.search_tree(tree, letter, window, cx);
                        }
                        return;
                    }
                };
                cx.stop_propagation();
                self.tree_event(tree, event, chord == "enter", window, cx);
                return;
            }
        };
        cx.stop_propagation();
        let Some(node) = rows.get(to).map(|(_, node)| node.id.clone()) else {
            return;
        };
        let drawn = self.drawn_tree(&tree.prefix, cx);
        drawn.want(node.clone());
        if is_search {
            drawn.choose(&node);
            cx.notify();
        } else {
            self.tree_event(tree, ViewEvent::TreeSelect(node), false, window, cx);
        }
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
        self.settle_on_found_row(window, cx);
        self.execute(&command, args.as_ref(), window, cx);
        true
    }

    /// Prepares the tree named `prefix` for drawing `rows`. In a tree that
    /// follows the editor, a change of the selection or of what it follows brings
    /// the selected node into view, and so does showing the tree again after other
    /// views. Having no selected node is a place to move from. A selection that only
    /// typing changed does not take the user away from where they scrolled to.
    fn follow_editor(
        &mut self,
        prefix: &str,
        selected: Option<&String>,
        follows: Option<Followed>,
        rows: &[(usize, TreeNode)],
        cx: &mut Context<Self>,
    ) {
        let frame = self.frame.borrow().frame;
        let tree = self.drawn_tree(prefix, cx);
        if tree.drawn.replace(frame) != Some(frame - 1) {
            (tree.followed, tree.clicked) = (None, None);
        }
        let was_shown = |row: Option<usize>| row.is_some_and(|row| tree.in_view.contains(&row));
        let row_shown = was_shown(tree.row);
        let clicked_shown = was_shown(tree.clicked.as_ref().and_then(|node| tree.row_of(node)));
        tree.show(rows);
        let followed = follows.map(|follows| (selected.cloned(), follows));
        let selected = selected.filter(|_| follows.is_some());
        let row = selected.and_then(|node| tree.row_of(node));
        let only_typed = matches!(
            (&tree.followed, &followed),
            (Some((_, before)), Some((_, now)))
                if before == now && matches!(now, Followed::MovedCaret(_))
        );
        let moved = tree.followed != followed;
        tree.followed = followed;
        if moved && (row_shown || !only_typed) {
            let clicked = tree.clicked.take();
            if let Some(selected) = selected
                // Moving a row the user just clicked would put another row
                // under the second click of a double click. The click may be
                // an old one that left the caret in place, so look again.
                && !(clicked.as_ref() == Some(selected) && clicked_shown)
            {
                tree.want(selected.clone());
            }
        } else if let Some(selected) = selected
            && row_shown
            && tree.row != row
        {
            // A node in view stays there when rows above it come and go.
            tree.want(selected.clone());
        }
        tree.row = row;
        tree.approach();
    }
}
