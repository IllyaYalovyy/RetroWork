//! The menus of the workbench: those of the menu bar and of status labels, and
//! the context menus of the editor, gutter, document tabs, tree nodes, list
//! rows and the lines of text in a view.
//!
//! Modules contribute the items, and the component library's popup menu shows
//! them. It has the keyboard while it is open: the arrows choose an item, Enter
//! runs it, and Escape or a click outside closes the menu. Left and Right go on
//! to the next menu of the bar. Alt with the letter that is underlined in a
//! title while Alt is held opens that menu. A line separates items whose orders
//! differ in their hundreds.
//!
//! A right-click first selects the tree node or list row under the pointer, and
//! the editor moves its cursor to the clicked place itself, so the commands and
//! their availability rules see the item under the pointer rather than an older
//! selection. The menu key and Shift+F10 open the menu of what has the
//! keyboard: the editor or a view's text, otherwise the item selected in the
//! tree or list clicked last. A node that a tree only highlights for the editor
//! is selected first, as by a right-click.

use super::*;
use gpui::{
    Anchor, Bounds, DismissEvent, HighlightStyle, KeyBinding, KeyBindingContextPredicate, Point,
    StyledText, UnderlineStyle, WeakEntity, anchored,
    assets::IconName,
    component::{
        Icon,
        input::EditorState,
        menu::{PopupMenu, PopupMenuItem},
    },
    deferred,
};
use retrowork_platform::{
    Choice, DocumentId, GroupId, GutterClick, MenuContext, MenuItem, MenuPlace, TextPoint,
};
use std::collections::HashSet;

mod start;

/// Opens the context menu of what has the keyboard. `key` is the chord that
/// was pressed, recorded as the operated shortcut.
#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = retrowork, no_json)]
pub struct ShowContextMenu {
    pub key: SharedString,
}

/// The keys bound to [`ShowContextMenu`].
pub(crate) const CONTEXT_MENU_KEYS: [&str; 2] = ["menu", "shift-f10"];

/// Opens the menu of the bar whose title has `letter` underlined.
#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = retrowork, no_json)]
pub struct OpenMenu {
    pub letter: char,
}

/// The menu on screen.
pub(super) struct ShownMenu {
    popup: Entity<PopupMenu>,
    source: MenuSource,
    /// The selected row of a tree or list that the menu acts on.
    subject: Option<String>,
    /// The rows that the popup shows.
    rows: Vec<MenuRow>,
    /// Whether an arrow key moved through them.
    walked: bool,
    /// Window position of the menu's corner.
    position: Point<Pixels>,
    /// Which shortcuts the rows name.
    scope: Scope,
    /// What had the keyboard when the menu opened.
    previous: FocusHandle,
    _dismissed: Subscription,
}

/// What a menu belongs to.
#[derive(Clone, PartialEq)]
enum MenuSource {
    /// A menu of the menu bar.
    Bar(MenuId),
    /// A menu of the status label with this automation id.
    Label(MenuId, String),
    /// A context menu. One opened with the pointer acts on the place it was
    /// opened at.
    Context(MenuContext, Option<MenuOrigin>),
}

/// What a pointer menu acts on.
#[derive(Clone, PartialEq)]
pub(super) enum MenuOrigin {
    Editor(DocumentId, TextPoint),
    Gutter(GutterClick),
    /// A group of the user's buttons or one of them, as the arguments that name
    /// it.
    Buttons(Value),
}

/// One item of a menu.
#[derive(Clone, PartialEq)]
struct MenuRow {
    /// Automation id, `menu.<menu>.<item>` or `context.<context name>.<item>`,
    /// also recorded as the operated control.
    id: String,
    title: String,
    /// The shortcut of the same command, shown at the right; empty for none.
    chord: String,
    action: RowAction,
    /// Why the command cannot run now, if it cannot.
    disabled: Option<String>,
    /// Whether what the command switches is on, or the row is the choice in
    /// effect.
    checked: bool,
    /// A line separates rows of different groups.
    group: i32,
    /// The document and text place a right-click in the editor landed on.
    clicked: Option<(DocumentId, TextPoint)>,
}

/// What a row of a menu does.
#[derive(Clone, PartialEq)]
enum RowAction {
    /// It runs a command with these arguments.
    Run(CommandId, Option<Value>),
    /// It opens a submenu with what the command can run with.
    Choose(CommandId, Vec<Choice>),
    /// It opens another menu, which has these rows.
    Open(Vec<MenuRow>),
}

impl RowAction {
    fn opens_submenu(&self) -> bool {
        !matches!(self, Self::Run(..))
    }
}

/// Height of a row of the library's popup menu.
const ROW_HEIGHT: f32 = 26.;
/// Distance between two rows.
const ROW_GAP: f32 = 2.;
/// What a line between two groups adds to the distance of the rows around it.
const LINE_HEIGHT: f32 = 8.;
/// Where the rows of a popup menu start, below its border.
const MENU_PADDING: f32 = 5.;

/// Binds the keys that open menus in the workbench's key context.
pub(super) fn bind_keys(cx: &mut App) {
    cx.bind_keys(CONTEXT_MENU_KEYS.map(|key| {
        let action = ShowContextMenu {
            key: SharedString::new_static(key),
        };
        KeyBinding::new(key, action, Some(KEY_CONTEXT))
    }));
    let context = KeyBindingContextPredicate::parse(KEY_CONTEXT).expect("valid key context");
    let context = Rc::new(context);
    let letters: Vec<_> = ('a'..='z')
        .map(|letter| {
            let (key, action) = (format!("alt-{letter}"), Box::new(OpenMenu { letter }));
            KeyBinding::load(&key, action, Some(Rc::clone(&context)), false, None, cx)
                .expect("a letter with Alt is a valid key")
        })
        .collect();
    cx.bind_keys(letters);
}

impl Workbench {
    /// Selects the item a right-click landed on with `select`, then opens the
    /// context menu of `context` at `position`. Views whose context has no
    /// items ignore the right-click, so nothing is selected there.
    pub(super) fn right_clicked(
        &mut self,
        context: MenuContext,
        select: ViewEvent,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open || self.path_prompt.is_some() {
            return;
        }
        let Some(view) = context.view().cloned() else {
            return;
        };
        if (self.platform.contributions())
            .context_menu_items(&context)
            .is_empty()
        {
            return;
        }
        self.pointed_at(&context, window, cx);
        if self.view_event(&ViewTarget::View(view), select, window, cx) {
            self.open_context_menu(context, position, None, window, cx);
            // The press must not go on to the workbench, which would take the
            // keyboard back from the menu.
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    /// Opens the menu of the tab of `document` in `group` at `position`, with
    /// the tab in front of its group and the group focused.
    pub(super) fn tab_right_clicked(
        &mut self,
        group: GroupId,
        document: DocumentId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open || self.path_prompt.is_some() || self.shutdown.is_some() {
            return;
        }
        self.menu_target = None;
        self.platform.activate_tab(group, document);
        self.after_change(window, cx);
        self.open_context_menu(MenuContext::Tab, position, None, window, cx);
        window.prevent_default();
        cx.stop_propagation();
    }

    /// Opens the menu of the tab of `view` at `position`, with the view in front
    /// of its dock.
    pub(super) fn panel_right_clicked(
        &mut self,
        view: &ViewId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open || self.path_prompt.is_some() || self.shutdown.is_some() {
            return;
        }
        self.menu_target = None;
        self.platform.activate_view(view);
        self.after_change(window, cx);
        self.open_context_menu(MenuContext::Panel, position, None, window, cx);
        window.prevent_default();
        cx.stop_propagation();
    }

    /// Opens the menu of what a module draws in `view`.
    pub(super) fn content_right_clicked(
        &mut self,
        view: &ViewId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open || self.path_prompt.is_some() || self.shutdown.is_some() {
            return;
        }
        self.menu_target = None;
        self.open_context_menu(
            MenuContext::Content(view.clone()),
            position,
            None,
            window,
            cx,
        );
    }

    /// Remembers that the user pointed at an item of `context`, whose menu
    /// the menu key then opens, and takes the keyboard from the editor.
    /// Views without a context menu leave both as they were.
    pub(super) fn pointed_at(
        &mut self,
        context: &MenuContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if (self.platform.contributions())
            .context_menu_items(context)
            .is_empty()
        {
            return;
        }
        self.menu_target = Some(context.clone());
        if self.editor_focused(window, cx) {
            self.focus.focus(window, cx);
        }
    }

    /// Opens the context menu of `input`, a view of `document`, at the
    /// pointer. The editor has already moved its cursor to the clicked place,
    /// unless the click was inside the selection, which it keeps with its
    /// cursor.
    pub(super) fn editor_right_clicked(
        &mut self,
        document: DocumentId,
        input: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open || self.path_prompt.is_some() {
            return;
        }
        self.menu_target = None;
        let state = input.read(cx);
        let Some(offset) = state.context_menu_offset() else {
            return;
        };
        let point = sources::text_point_at(state.text(), offset);
        // The group of the click took the focus first. Its view now shows the
        // editor that commands read the selection from.
        self.settle_views(window, cx);
        // The menu takes the keyboard before the editor's focus is reported.
        self.use_held_document(document);
        let position = window.mouse_position();
        let clicked = Some(MenuOrigin::Editor(document, point));
        self.open_context_menu(MenuContext::Editor, position, clicked, window, cx);
    }

    /// Opens the context menu of the focused editor or text below its caret, or
    /// else of the item selected in the tree or list pointed at last, below
    /// that item. Nothing opens when that item is not drawn.
    pub(super) fn on_show_context_menu(
        &mut self,
        action: &ShowContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open || self.path_prompt.is_some() {
            return;
        }
        self.select_found_row(window, cx);
        let place = if self.editor_focused(window, cx) {
            let prefix = self.active_prefix();
            let position = (self.drawn_position(&format!("{prefix}.caret")))
                .or_else(|| self.drawn_position(&format!("{prefix}.source")));
            position.map(|position| (MenuContext::Editor, position))
        } else if let Some(prefix) = &self.focused_text {
            let position = (self.drawn_position(&format!("{prefix}.caret")))
                .or_else(|| self.drawn_position(&format!("{prefix}.lines")));
            position.map(|position| (MenuContext::Text, position))
        } else {
            let target = self.focused_tree_menu(window);
            (target.or_else(|| self.menu_target.clone())).and_then(|context| {
                let position = self.drawn_position(&self.selected_item(&context)?)?;
                Some((context, position))
            })
        };
        let Some((context, position)) = place else {
            return;
        };
        self.activated(&format!("key.{}", action.key));
        if let Some((target, node)) = self.followed_node(&context)
            && !self.view_event(&target, ViewEvent::TreeSelect(node), window, cx)
        {
            return;
        }
        self.open_context_menu(context, position, None, window, cx);
    }

    /// Whether the editor of the active source has the keyboard.
    fn editor_focused(&self, window: &Window, cx: &App) -> bool {
        (self.platform.shell().active_document())
            .and_then(|document| self.source_editors.get(&document.id))
            .is_some_and(|editor| editor.input.read(cx).focus_handle(cx).is_focused(window))
    }

    /// The node of `context` that its tree highlights to follow the editor.
    fn followed_node(&self, context: &MenuContext) -> Option<(ViewTarget, String)> {
        let view = context.view()?;
        let tree = self.platform.view_content(view)?.into_tree()?;
        tree.follows?;
        Some((ViewTarget::View(view.clone()), tree.selected?))
    }

    /// The automation id of the node or row of `context` that its view has
    /// selected.
    fn selected_item(&self, context: &MenuContext) -> Option<String> {
        let view = context.view()?;
        match (context, self.platform.view_content(view)?) {
            (MenuContext::TreeNode(_), ViewContent::Tree(tree)) => {
                Some(format!("view.{view}.node.{}", tree.selected?))
            }
            (MenuContext::ListRow(_), ViewContent::Table(table)) => {
                Some(format!("view.{view}.row.{}", table.selected?))
            }
            _ => None,
        }
    }

    /// Below the left end of element `id` as the last frame drew it, if it
    /// was visible.
    fn drawn_position(&self, id: &str) -> Option<Point<Pixels>> {
        let frame = self.frame.borrow();
        let node = frame.nodes.iter().find(|node| node.id == id)?;
        let visible = node.visible?;
        Some(gpui::point(
            gpui::px(visible.x) + px(16.),
            gpui::px(visible.y + visible.height),
        ))
    }

    /// Opens the menu of the bar that belongs to the letter pressed with Alt.
    pub(super) fn on_open_menu(
        &mut self,
        action: &OpenMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let menus = self.bar_menus();
        match (menus.into_iter()).find(|menu| menu.letter == Some(action.letter)) {
            Some(menu) if !self.dialog_open && self.path_prompt.is_none() => {
                self.toggle_menu(MenuSource::Bar(menu.id), window, cx);
            }
            _ => cx.propagate(),
        }
    }

    /// Goes on from an open menu of the bar to the one on its right, or on its
    /// left. The first follows the last.
    pub(super) fn step_menu(&mut self, right: bool, window: &mut Window, cx: &mut Context<Self>) {
        let menus = self.bar_menus();
        let open = self.open_bar_menu();
        let Some(at) = (menus.iter()).position(|menu| Some(&menu.id) == open) else {
            cx.propagate();
            return;
        };
        let step = if right { 1 } else { menus.len() - 1 };
        let next = menus[(at + step) % menus.len()].id.clone();
        self.toggle_menu(MenuSource::Bar(next), window, cx);
    }

    /// The menu of the bar that is open.
    fn open_bar_menu(&self) -> Option<&MenuId> {
        match &self.menu.as_ref()?.source {
            MenuSource::Bar(menu) => Some(menu),
            _ => None,
        }
    }

    /// Whether the status label with this automation id has its menu open.
    pub(super) fn label_menu_open(&self, label: &str) -> bool {
        (self.menu.as_ref()).is_some_and(
            |shown| matches!(&shown.source, MenuSource::Label(_, source) if source == label),
        )
    }

    /// Opens `menu` above the status label with this automation id, or closes
    /// it if it is open.
    pub(super) fn toggle_label_menu(
        &mut self,
        menu: &MenuId,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_menu(
            MenuSource::Label(menu.clone(), label.to_owned()),
            window,
            cx,
        );
    }

    /// Opens a menu at the title or status label it belongs to, or closes it if
    /// it is open.
    fn toggle_menu(&mut self, source: MenuSource, window: &mut Window, cx: &mut Context<Self>) {
        if (self.menu.as_ref()).is_some_and(|shown| shown.source == source) {
            self.leave_menus(window, cx);
            cx.notify();
            return;
        }
        let (control, y) = match &source {
            MenuSource::Bar(menu) => (format!("menu.{menu}"), px(MENU_BAR_HEIGHT)),
            MenuSource::Label(_, label) => (
                label.clone(),
                window.viewport_size().height - px(STATUS_BAR_HEIGHT),
            ),
            MenuSource::Context(..) => return,
        };
        let left = (self.frame.borrow().nodes.iter())
            .find(|node| node.id == control)
            .map_or(0., |node| node.bounds.x);
        self.open_menu(source, gpui::point(gpui::px(left), y), window, cx);
    }

    /// Shows the items of `context` with their commands' availability at
    /// `position`. A context without items opens nothing. A pointer menu acts on
    /// what it was opened at.
    pub(super) fn open_context_menu(
        &mut self,
        context: MenuContext,
        position: Point<Pixels>,
        origin: Option<MenuOrigin>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_menu(MenuSource::Context(context, origin), position, window, cx);
    }

    /// Shows the menu of `source` with its corner at `position`, in place of one
    /// that is open already. One without items opens nothing.
    fn open_menu(
        &mut self,
        source: MenuSource,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // What had the keyboard before the first of several menus gets it back.
        let replaced = (self.menu.as_ref())
            .filter(|shown| (shown.popup.focus_handle(cx)).contains_focused(window, cx));
        let (previous, focused) = match replaced {
            Some(shown) => (shown.previous.clone(), shown.scope),
            None => (
                window.focused(cx).unwrap_or_else(|| self.focus.clone()),
                Scope::focused(window),
            ),
        };
        let scope = match &source {
            MenuSource::Context(MenuContext::Editor | MenuContext::Text, _) => Scope::Editor,
            MenuSource::Context(..) => Scope::Workbench,
            _ => focused,
        };
        self.select_found_row(window, cx);
        let rows = self.menu_rows(&source, scope);
        if rows.is_empty() {
            return;
        }
        let subject = self.menu_subject(&source);
        self.take_menu();
        if let Some(id) = source.context_id() {
            (self.platform.shell_mut().trace_mut()).record("context_menu.opened", id);
        }
        let items = self.popup_items(&source, &rows, scope, window, cx);
        let action_context = previous.clone();
        let popup = PopupMenu::build(window, cx, move |menu, window, _| {
            let menu = fitted(menu, window).action_context(action_context);
            with_lines(menu.min_w(px(230.)), items)
        });
        let dismissed = cx.subscribe(&popup, |this, popup, _: &DismissEvent, cx| {
            if (this.menu.as_ref()).is_some_and(|shown| shown.popup == popup) {
                this.take_menu();
                cx.notify();
            }
        });
        popup.focus_handle(cx).focus(window, cx);
        self.menu = Some(ShownMenu {
            popup,
            source,
            subject,
            rows,
            walked: false,
            position,
            scope,
            previous,
            _dismissed: dismissed,
        });
        cx.notify();
    }

    /// Takes the open menu off the screen and returns what had the keyboard
    /// before it.
    pub(super) fn take_menu(&mut self) -> Option<FocusHandle> {
        let shown = self.menu.take()?;
        if let Some(id) = shown.source.context_id() {
            (self.platform.shell_mut().trace_mut()).record("context_menu.closed", id);
        }
        Some(shown.previous)
    }

    /// Closes an open menu and gives the keyboard back to what had it before,
    /// so that a dialog or a list over the window can return it there.
    pub(super) fn leave_menus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(previous) = self.take_menu().or_else(|| self.return_focus.take()) {
            previous.focus(window, cx);
        }
    }

    /// Shows what has changed about the commands of the open menu. The menu of a
    /// row closes when another row was selected, because its commands would act
    /// on that one.
    pub(super) fn refresh_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shown) = &self.menu else {
            return;
        };
        let rows = self.menu_rows(&shown.source, shown.scope);
        if rows.is_empty() || self.menu_subject(&shown.source) != shown.subject {
            self.leave_menus(window, cx);
            return;
        }
        // The library forgets the selected row when its menu changes, and closes
        // the submenu of that. So the change waits until the user has left the
        // submenu, or until the menu opens again.
        if rows == shown.rows || shown.walked || self.is_at_choices(&shown.rows, window) {
            return;
        }
        let popup = shown.popup.clone();
        let items = self.popup_items(&shown.source, &rows, shown.scope, window, cx);
        popup.update(cx, |popup, cx| {
            popup.rebuild(window, cx, |menu, _, _| with_lines(menu, items));
        });
        if let Some(shown) = &mut self.menu {
            shown.rows = rows;
        }
    }

    /// The row that the commands in the menu of `source` act on.
    fn menu_subject(&self, source: &MenuSource) -> Option<String> {
        match source {
            MenuSource::Context(context, _) => self.selected_item(context),
            MenuSource::Bar(_) | MenuSource::Label(..) => None,
        }
    }

    /// Notes that an arrow key moves through the open menu.
    pub(super) fn menu_key(&mut self, key: &Keystroke) {
        if let Some(shown) = &mut self.menu {
            shown.walked |= matches!(key.key.as_str(), "up" | "down");
        }
    }

    /// Whether the submenu of one of `rows` is open, or the pointer is on such a
    /// row, which opens it in the next frame.
    fn is_at_choices(&self, rows: &[MenuRow], window: &Window) -> bool {
        let pointer = window.mouse_position();
        let frame = self.frame.borrow();
        let mut rows = rows
            .iter()
            .filter(|row| row.action.opens_submenu() && row.disabled.is_none());
        rows.any(|row| {
            (frame.nodes.iter()).any(|node| match node.id.strip_prefix(&row.id) {
                Some("") => node.bounds.contains(pointer),
                Some(rest) => rest.starts_with('.'),
                None => false,
            })
        })
    }

    fn menu_rows(&self, source: &MenuSource, scope: Scope) -> Vec<MenuRow> {
        match source {
            MenuSource::Bar(menu) | MenuSource::Label(menu, _) => self.bar_rows(menu, scope),
            MenuSource::Context(context, origin) => {
                self.context_rows(context, origin.as_ref(), scope)
            }
        }
    }

    /// The items of `menu` and the menus that open from it, in order.
    fn bar_rows(&self, menu: &MenuId, scope: Scope) -> Vec<MenuRow> {
        let contributions = self.platform.contributions();
        let items = (contributions.menu_items(menu).into_iter())
            .filter_map(|item| Some((item.order, &*item.id, self.item_row(item, scope)?)));
        let submenus = contributions.submenus(menu).filter_map(|submenu| {
            let rows = self.bar_rows(&submenu.id, scope);
            let row = (!rows.is_empty()).then(|| MenuRow {
                id: format!("menu.{}", submenu.id),
                title: submenu.title.clone(),
                chord: String::new(),
                action: RowAction::Open(rows),
                disabled: None,
                checked: false,
                group: submenu.order.div_euclid(100),
                clicked: None,
            });
            Some((submenu.order, submenu.id.as_str(), row?))
        });
        let mut rows: Vec<_> = items.chain(submenus).collect();
        rows.sort_by_key(|(order, id, _)| (*order, *id));
        rows.into_iter().map(|(_, _, row)| row).collect()
    }

    /// The row of `item`, unless its command is hidden now.
    fn item_row(&self, item: &MenuItem, scope: Scope) -> Option<MenuRow> {
        let (command, args) = (&item.command, item.args.as_ref());
        let disabled = self.menu_disabled_reason(command, args);
        if (self.platform).command_hidden(command, disabled.is_some()) {
            return None;
        }
        let choices = match args {
            None => self.platform.command_choices(command),
            Some(_) => None,
        };
        Some(MenuRow {
            id: format!("menu.{}.{}", item.menu, item.id),
            title: item.title.clone(),
            chord: self.shown_chord(scope, command, args, item.key.as_ref()),
            checked: self.platform.command_checked(command) == Some(true),
            action: match choices {
                Some(choices) => RowAction::Choose(command.clone(), choices),
                None => RowAction::Run(command.clone(), args.cloned()),
            },
            disabled,
            group: item.order.div_euclid(100),
            clicked: None,
        })
    }

    /// How the shortcut of `command` with `args` is written, or else the key
    /// `known` for what it does. Empty without any.
    fn shown_chord(
        &self,
        scope: Scope,
        command: &CommandId,
        args: Option<&Value>,
        known: Option<&KeyChord>,
    ) -> String {
        let chord = self.keymap.chord(scope, command, args);
        (chord.as_ref().or(known)).map_or_else(String::new, KeyChord::display)
    }

    /// Reports whether a menu action can run, including Exit during the shutdown wait.
    fn menu_disabled_reason(&self, command: &CommandId, args: Option<&Value>) -> Option<String> {
        if self.can_repeat_quit(command) {
            return None;
        }
        self.platform.command_disabled_reason(command, args)
    }

    fn context_rows(
        &self,
        context: &MenuContext,
        origin: Option<&MenuOrigin>,
        scope: Scope,
    ) -> Vec<MenuRow> {
        let contributions = self.platform.contributions();
        let name = context.name();
        let (clicked, pointed) = match origin {
            Some(MenuOrigin::Editor(document, point)) => (Some((*document, *point)), None),
            Some(MenuOrigin::Gutter(click)) => (None, Some(serde_json::json!(click))),
            Some(MenuOrigin::Buttons(args)) => (None, Some(args.clone())),
            None => (None, None),
        };
        (contributions.context_menu_items(context).into_iter())
            .flat_map(|item| {
                let id = format!("context.{name}.{}", item.id);
                let choices = (item.args.is_none())
                    .then(|| self.platform.command_choices(&item.command))
                    .flatten();
                // A command that is a choice among values has a row for each.
                if let Some(choices) = choices {
                    let rows = choices.into_iter().map(|choice| MenuRow {
                        id: format!("{id}.{}", choice.id),
                        title: choice.label,
                        chord: String::new(),
                        action: RowAction::Run(item.command.clone(), Some(choice.args)),
                        disabled: choice.unavailable,
                        checked: choice.selected,
                        group: item.order.div_euclid(100),
                        clicked: None,
                    });
                    return rows.collect();
                }
                let args = pointed.clone().or_else(|| item.args.clone());
                let disabled = self
                    .platform
                    .command_disabled_reason(&item.command, args.as_ref());
                if self.platform.command_hidden_in_context(
                    &item.command,
                    args.as_ref(),
                    disabled.is_some(),
                ) {
                    return Vec::new();
                }
                vec![MenuRow {
                    id,
                    title: item.title.clone(),
                    chord: self.shown_chord(
                        scope,
                        &item.command,
                        item.args.as_ref(),
                        item.key.as_ref(),
                    ),
                    action: RowAction::Run(item.command.clone(), args),
                    disabled,
                    checked: false,
                    group: item.order.div_euclid(100),
                    clicked,
                }]
            })
            .collect()
    }

    /// The items of the library's menu for `rows`, with the group of each.
    fn popup_items(
        &self,
        source: &MenuSource,
        rows: &[MenuRow],
        scope: Scope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<(i32, PopupMenuItem)> {
        let tells_reasons = source.context_id().is_some();
        (rows.iter())
            .map(|row| {
                let submenu = match &row.action {
                    RowAction::Run(command, args) => {
                        let (owner, frame) = (cx.weak_entity(), Rc::clone(&self.frame));
                        let run = (command.clone(), args.clone());
                        let item = row.clone().item(run, tells_reasons, owner, frame);
                        return (row.group, item);
                    }
                    RowAction::Choose(command, choices) => {
                        let (id, command) = (row.id.clone(), command.clone());
                        let choices = self.choice_items(id, command, choices.clone(), scope, cx);
                        PopupMenu::build(window, cx, |menu, window, _| {
                            choices(fitted(menu, window))
                        })
                    }
                    RowAction::Open(rows) => {
                        let items = self.popup_items(source, rows, scope, window, cx);
                        PopupMenu::build(window, cx, |menu, window, _| {
                            with_lines(fitted(menu, window), items)
                        })
                    }
                };
                let item = PopupMenuItem::submenu(row.title.clone(), submenu)
                    .disabled(row.disabled.is_some());
                (row.group, item)
            })
            .collect()
    }

    /// Adds the choices of `command` to a menu of the component library, and
    /// after a line the commands that change what there is to choose from.
    /// Picking a choice records `control` as operated and runs the command with
    /// it. The rows name the shortcuts of `scope`.
    pub(super) fn choice_items(
        &self,
        control: String,
        command: CommandId,
        choices: Vec<Choice>,
        scope: Scope,
        cx: &mut Context<Self>,
    ) -> impl Fn(PopupMenu) -> PopupMenu + use<> {
        type Pick = (ChoiceRow, String, CommandId, Option<Value>);
        let rows: Vec<Pick> = (choices.iter().zip(choice_ids(&choices)))
            .map(|(choice, id)| {
                let row = ChoiceRow {
                    id: format!("{control}.{id}"),
                    title: choice.label.clone(),
                    chord: self.shown_chord(scope, &command, Some(&choice.args), None),
                    selected: choice.selected,
                    refused: choice.unavailable.clone(),
                    disabled: None,
                };
                (
                    row,
                    control.clone(),
                    command.clone(),
                    Some(choice.args.clone()),
                )
            })
            .collect();
        let changers: Vec<Pick> = (self.platform.choice_changers(&command).into_iter())
            .map(|spec| {
                let id = format!("{control}.{}", spec.id);
                let row = ChoiceRow {
                    id: id.clone(),
                    title: spec.title.clone(),
                    chord: self.shown_chord(scope, &spec.id, None, None),
                    selected: false,
                    refused: None,
                    disabled: self.platform.command_disabled_reason(&spec.id, None),
                };
                (row, id, spec.id.clone(), None)
            })
            .collect();
        let (owner, frame) = (cx.weak_entity(), Rc::clone(&self.frame));
        move |menu| {
            let add = |menu: PopupMenu, (row, control, command, args): &Pick| {
                let owner = owner.clone();
                let (control, command, args) = (control.clone(), command.clone(), args.clone());
                let item = row.clone().item(Rc::clone(&frame));
                menu.item(item.on_click(move |_, window, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        this.activated(&control);
                        this.execute(&command, args.as_ref(), window, cx);
                    });
                }))
            };
            let menu = rows.iter().fold(menu, add);
            if changers.is_empty() {
                return menu;
            }
            changers.iter().fold(menu.separator(), add)
        }
    }

    /// The open menu, drawn above everything at its position. A click beside a
    /// menu of the bar or of a status label only closes it: a backdrop keeps it
    /// from what is below, except from the other titles of the bar.
    pub(super) fn render_menu(&self) -> Option<impl IntoElement + use<>> {
        let shown = self.menu.as_ref()?;
        let (corner, margin, covered_from) = match shown.source {
            MenuSource::Bar(_) => (Anchor::TopLeft, 0., Some(MENU_BAR_HEIGHT)),
            MenuSource::Label(..) => (Anchor::BottomLeft, 0., Some(0.)),
            MenuSource::Context(..) => (Anchor::TopLeft, 8., None),
        };
        let backdrop = covered_from.map(|top| {
            let backdrop = div().id("menu-backdrop").absolute().occlude();
            backdrop.top(px(top)).left_0().right_0().bottom_0()
        });
        // The title or label of any other menu tells that it is open.
        let probe = (shown.source.context_id())
            .map(|id| Probe::new(id.clone(), Role::Menu, id).element(&self.frame));
        let popup = div()
            .relative()
            .child(shown.popup.clone())
            .children(probe)
            .child(self.record_submenu_rows(shown));
        let placed = anchored()
            .position(shown.position)
            .anchor(corner)
            .snap_to_window_with_margin(px(margin))
            .child(popup);
        let layer = div().absolute().inset_0().children(backdrop).child(placed);
        Some(deferred(layer).with_priority(gpui::base::POPUP_PRIORITY))
    }

    /// Records where the rows that open a submenu are. The library draws these
    /// itself, so their places follow from the row next to them that has a
    /// record of its own.
    fn record_submenu_rows(&self, shown: &ShownMenu) -> impl IntoElement + use<> {
        let mut lines = 0.;
        let rows: Vec<(f32, MenuRow)> = (shown.rows.iter().enumerate())
            .map(|(at, row)| {
                if at > 0 && shown.rows[at - 1].group != row.group {
                    lines += 1.;
                }
                (lines, row.clone())
            })
            .collect();
        let frame = Rc::clone(&self.frame);
        canvas(
            move |menu, _, _| {
                let below_first =
                    |at: usize| px((ROW_HEIGHT + ROW_GAP) * at as f32 + LINE_HEIGHT * rows[at].0);
                // The menu may be scrolled.
                let known = (rows.iter().enumerate()).find_map(|(at, (_, row))| {
                    let frame = frame.borrow();
                    let drawn = frame.nodes.iter().rev().find(|node| node.id == row.id)?;
                    let middle = drawn.bounds.y + drawn.bounds.height / 2.;
                    Some(gpui::px(middle) - below_first(at))
                });
                let first = known.unwrap_or(menu.top() + px(MENU_PADDING + ROW_HEIGHT / 2.));
                for (at, (_, row)) in rows.iter().enumerate() {
                    if row.action.opens_submenu() {
                        let middle = gpui::point(menu.center().x, first + below_first(at));
                        let size = gpui::size(menu.size.width, px(ROW_HEIGHT));
                        let bounds = Bounds::centered_at(middle, size);
                        row.probe().record(&frame, bounds, menu);
                    }
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }

    /// The menus of the bar that have items.
    fn bar_menus(&self) -> Vec<BarMenu> {
        let contributions = self.platform.contributions();
        let mut taken = HashSet::new();
        (contributions.menus().into_iter())
            .filter(|menu| {
                menu.place == MenuPlace::Bar && !contributions.menu_items(&menu.id).is_empty()
            })
            .map(|menu| BarMenu {
                id: menu.id.clone(),
                title: menu.title.clone(),
                letter: (menu.title.chars())
                    .map(|letter| letter.to_ascii_lowercase())
                    .find(|letter| letter.is_ascii_lowercase() && taken.insert(*letter)),
            })
            .collect()
    }

    pub(super) fn render_menu_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let titles = (self.bar_menus().into_iter()).map(|menu| self.render_menu_title(menu, cx));
        div()
            .h(px(MENU_BAR_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .px_1()
            .border_b_1()
            .border_color(border_light())
            .children(titles)
    }

    fn render_menu_title(&self, menu: BarMenu, cx: &mut Context<Self>) -> Stateful<Div> {
        let BarMenu { id, title, letter } = menu;
        let open = self.open_bar_menu();
        let selected = open == Some(&id);
        let element_id = format!("menu.{id}");
        let source = MenuSource::Bar(id);
        let underlined = (title.char_indices())
            .find(|(_, shown)| self.alt_held && letter == Some(shown.to_ascii_lowercase()))
            .map(|(at, shown)| {
                let underline = UnderlineStyle {
                    thickness: gpui::px(1.),
                    ..UnderlineStyle::default()
                };
                let style = HighlightStyle {
                    underline: Some(underline),
                    ..HighlightStyle::default()
                };
                (at..at + shown.len_utf8(), style)
            });
        div()
            .id(eid(element_id.clone()))
            .relative()
            .h_full()
            .px_2()
            .flex()
            .items_center()
            .map(|this| {
                if selected {
                    this.bg(selection()).text_color(selection_text())
                } else {
                    this.hover(|style| style.bg(hover()))
                }
            })
            // With a menu open, moving along the bar switches menus.
            .when(open.is_some() && !selected, |this| {
                let source = source.clone();
                this.on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                    if *hovered && this.open_bar_menu().is_some() {
                        this.toggle_menu(source.clone(), window, cx);
                    }
                }))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    // The workbench would take the keyboard from the menu.
                    window.prevent_default();
                    cx.stop_propagation();
                    this.toggle_menu(source.clone(), window, cx);
                }),
            )
            .child(StyledText::new(title.clone()).with_highlights(underlined))
            .child(
                Probe::new(element_id, Role::Menu, title)
                    .selected(selected)
                    .element(&self.frame),
            )
    }
}

/// A menu of the bar.
struct BarMenu {
    id: MenuId,
    title: String,
    /// The first letter of the title that no menu before it has. With Alt it
    /// opens the menu.
    letter: Option<char>,
}

/// Keeps the first occurrence of each choice id and gives duplicates numbered
/// suffixes that cannot take a later choice's original id.
fn choice_ids(choices: &[Choice]) -> Vec<String> {
    let reserved: HashSet<_> = choices.iter().map(|choice| choice.id.as_str()).collect();
    let mut seen = HashSet::new();
    let mut suffixes = 1_usize..;
    choices
        .iter()
        .map(|choice| {
            let id = choice.id.as_str();
            if seen.insert(id) {
                return id.to_owned();
            }
            suffixes
                .by_ref()
                .map(|suffix| format!("{id}#{suffix}"))
                .find(|candidate| !reserved.contains(candidate.as_str()))
                .expect("there are fewer choice ids than suffixes")
        })
        .collect()
}

/// `menu` scrolls when the window is too low for it.
pub(super) fn fitted(menu: PopupMenu, window: &Window) -> PopupMenu {
    let height = window.viewport_size().height - px(MENU_BAR_HEIGHT + STATUS_BAR_HEIGHT);
    menu.scrollable(true).max_h(height)
}

/// Adds `items`, each with its group, and a line between two groups.
fn with_lines(menu: PopupMenu, items: Vec<(i32, PopupMenuItem)>) -> PopupMenu {
    let mut last_group = None;
    items.into_iter().fold(menu, |menu, (group, item)| {
        let menu = match last_group.replace(group) {
            Some(last) if last != group => menu.separator(),
            _ => menu,
        };
        menu.item(item)
    })
}

/// A row of a list of choices.
#[derive(Clone)]
pub(super) struct ChoiceRow {
    id: String,
    title: String,
    /// The shortcut that picks it; empty for none.
    chord: String,
    selected: bool,
    /// Why the choice would not work, which its row says. It can be picked
    /// nevertheless.
    refused: Option<String>,
    /// Why the row cannot be picked, if it cannot.
    disabled: Option<String>,
}

impl ChoiceRow {
    /// The row in a list that opens with the current choice in view, however long it is.
    pub(super) fn current_item(self, frame: SharedFrame) -> PopupMenuItem {
        let selected = self.selected;
        self.item(frame).checked(selected)
    }

    /// A row that has no shortcut and can always be picked.
    pub(super) fn new(id: String, title: String, selected: bool) -> Self {
        Self {
            id,
            title,
            chord: String::new(),
            selected,
            refused: None,
            disabled: None,
        }
    }

    pub(super) fn item(self, frame: SharedFrame) -> PopupMenuItem {
        let (selected, enabled) = (self.selected, self.disabled.is_none());
        let title = self.title.clone();
        let item = PopupMenuItem::element(move |_, _| {
            let probe = Probe::new(self.id.clone(), Role::MenuItem, self.title.clone())
                .selected(selected)
                .disabled_reason(self.disabled.clone());
            let probe = match self.refused.as_ref().unwrap_or(&self.chord) {
                value if value.is_empty() => probe,
                value => probe.value(value.clone()),
            };
            let warning =
                (self.refused.is_some()).then(|| Icon::new(IconName::TriangleAlert).size(px(14.)));
            let muted = |text: &String| div().text_color(text_muted()).child(text.clone());
            div()
                .relative()
                .w_full()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .children(warning)
                        .child(self.title.clone())
                        .child(muted(&self.chord).ml_auto().pl_4()),
                )
                .children(self.refused.as_ref().map(|reason| muted(reason).text_xs()))
                .child(probe.element(&frame))
        });
        marked(item, title, selected).disabled(!enabled)
    }
}

/// Puts a check mark before `item` if it is `on`, and names it for screen
/// readers. The mark of the library itself would also scroll a menu that is too
/// long for the window, so that its first rows are out of view from the start.
fn marked(item: PopupMenuItem, title: String, on: bool) -> PopupMenuItem {
    if on {
        let name = format!("{title}, on");
        item.icon(IconName::Check).accessibility_label(name)
    } else {
        item.accessibility_label(title)
    }
}

impl MenuSource {
    /// Automation id of a context menu, `context.<context name>`.
    fn context_id(&self) -> Option<String> {
        match self {
            Self::Context(context, _) => Some(format!("context.{}", context.name())),
            Self::Bar(_) | Self::Label(..) => None,
        }
    }
}

impl MenuRow {
    fn probe(&self) -> Probe {
        let value = match &self.action {
            RowAction::Choose(_, choices) => (choices.iter().find(|choice| choice.selected))
                .map(|choice| choice.label.clone())
                .unwrap_or_default(),
            RowAction::Run(..) | RowAction::Open(_) => self.chord.clone(),
        };
        let probe = Probe::new(self.id.clone(), Role::MenuItem, self.title.clone())
            .selected(self.checked)
            .disabled_reason(self.disabled.clone());
        if value.is_empty() {
            probe
        } else {
            probe.value(value)
        }
    }

    /// Shows the title and the shortcut. An enabled item runs `command` with
    /// `args` when clicked or confirmed. A disabled one shows why, in the row if
    /// `tells_reasons` and else in a tooltip.
    fn item(
        self,
        (command, args): (CommandId, Option<Value>),
        tells_reasons: bool,
        owner: WeakEntity<Workbench>,
        frame: SharedFrame,
    ) -> PopupMenuItem {
        let row = self.clone();
        let (title, checked) = (self.title.clone(), self.checked);
        let item = PopupMenuItem::element(move |_, _| {
            let (beside, on_hover) = match row.disabled.clone() {
                Some(reason) if tells_reasons => (Some(reason), None),
                reason => (None, reason),
            };
            div()
                .id(eid(row.id.clone()))
                .relative()
                .w_full()
                .flex()
                .justify_between()
                .gap_6()
                .items_center()
                .child(row.title.clone())
                .when_some(beside, |shown, reason| {
                    let id = format!("{}.reason", row.id);
                    shown.child(
                        div()
                            .relative()
                            .text_xs()
                            .text_color(text_muted())
                            .child(reason.clone())
                            .child(Probe::new(id, Role::Text, reason).element(&frame)),
                    )
                })
                .when_some(on_hover, |shown, reason| {
                    shown.tooltip(move |window, cx| Tooltip::new(reason.clone()).build(window, cx))
                })
                .child(div().text_color(text_muted()).child(row.chord.clone()))
                .child(row.probe().element(&frame))
        })
        .disabled(self.disabled.is_some())
        .on_click(move |_, window, cx| {
            let _ = owner.update(cx, |this, cx| {
                this.activated(&self.id);
                if let Some((document, point)) = self.clicked
                    && let Some(editor) = this.source_editors.get(&document)
                {
                    // Point commands use the click. Range commands still use
                    // the selection the editor kept around that click.
                    sources::report_session_selection(
                        &this.platform,
                        document,
                        editor.input.read(cx),
                        point,
                    );
                }
                this.settle_on_found_row(window, cx);
                this.execute(&command, args.as_ref(), window, cx);
            });
        });
        marked(item, title, checked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use retrowork_platform::{
        ActivationContext, ActivationError, Module, ModuleManifest, core::COMMAND_CLEAR_OUTPUT,
    };

    /// A module with one item in the editor's context menu.
    struct Menu;

    impl Module for Menu {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.menu", "Menu", semver::Version::new(0, 1, 0))
        }

        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            let command = CommandId::literal(COMMAND_CLEAR_OUTPUT);
            cx.context_menu_item(MenuContext::Editor, "clear", "Clear", command, None, 1)
        }
    }

    /// A background completion may be applied before an opened menu is first
    /// drawn; Escape must still reach the menu.
    #[gpui::test]
    fn a_change_before_the_menu_is_drawn_leaves_it_the_keyboard(cx: &mut TestAppContext) {
        let platform = Platform::builder().module(Menu).build();
        let (window, workbench) = open_test_workbench(platform, cx);
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            workbench.update(cx, |workbench, cx| {
                let position = gpui::point(px(100.), px(100.));
                workbench.open_context_menu(MenuContext::Editor, position, None, window, cx);
                workbench.after_change(window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        let open = |cx: &mut TestAppContext| {
            workbench.read_with(cx, |workbench, _| workbench.menu.is_some())
        };
        assert!(open(cx));
        cx.simulate_keystrokes(window, "escape");
        cx.run_until_parked();
        assert!(!open(cx), "Escape did not reach the menu");
    }
}
