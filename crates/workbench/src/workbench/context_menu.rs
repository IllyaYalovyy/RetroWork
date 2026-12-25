//! Context menus of the editor, gutter, document tabs, tree nodes, list rows
//! and the lines of text in a view.
//!
//! Modules contribute items to a [`MenuContext`]; the workbench shows them in
//! the component library's popup menu. A right-click first selects the tree
//! node or list row under the pointer, and the editor moves its cursor to the
//! clicked place itself, so the commands and their availability rules see
//! the item under the pointer rather than an older selection. The menu key
//! and Shift+F10 open the menu of what has the keyboard: the editor or a
//! view's text, otherwise the item selected in the tree or list clicked last. A
//! node that a tree only highlights for the editor is selected first, as by a
//! right-click.
//!
//! An item runs its command as a menu bar item does. Escape and a click
//! outside close the menu without running anything.

use super::*;
use gpui::{
    DismissEvent, KeyBinding, Point, WeakEntity, anchored,
    component::{
        input::EditorState,
        menu::{PopupMenu, PopupMenuItem},
    },
    deferred,
};
use retrowork_platform::{DocumentId, GroupId, GutterClick, MenuContext, TextPoint};

/// Opens the context menu of what has the keyboard. `key` is the chord that
/// was pressed, recorded as the operated shortcut.
#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = retrowork, no_json)]
pub struct ShowContextMenu {
    pub key: SharedString,
}

/// The keys bound to [`ShowContextMenu`].
pub(crate) const CONTEXT_MENU_KEYS: [&str; 2] = ["menu", "shift-f10"];

/// The context menu on screen.
pub(super) struct ShownContextMenu {
    menu: Entity<PopupMenu>,
    /// Window position of the menu's top-left corner.
    position: Point<Pixels>,
    /// Automation id of the menu, `context.<context name>`.
    pub(super) id: String,
    /// What had the keyboard when the menu opened.
    pub(super) previous: FocusHandle,
    context: MenuContext,
    origin: Option<MenuOrigin>,
    hints: Vec<(Option<String>, String)>,
    _dismissed: Subscription,
}

/// The source position a pointer menu acts on.
#[derive(Clone, Copy)]
pub(super) enum MenuOrigin {
    Editor(DocumentId, TextPoint),
    Gutter(GutterClick),
}

/// One item of a menu about to open.
struct ContextRow {
    /// Automation id, `context.<context name>.<item>`, also recorded as the
    /// operated control.
    id: String,
    title: String,
    /// The shortcut of the same command, shown at the right; empty for none.
    chord: String,
    command: CommandId,
    args: Option<Value>,
    /// Why the command cannot run now, if it cannot.
    disabled: Option<String>,
    /// Whether the row is the choice in effect, which gets a check mark.
    selected: bool,
    /// A line separates rows of different groups.
    group: i32,
    /// The document and text place a right-click in the editor landed on.
    clicked: Option<(DocumentId, TextPoint)>,
}

/// Binds the context menu keys in the workbench's key context.
pub(super) fn bind_keys(cx: &mut App) {
    let bindings = CONTEXT_MENU_KEYS.map(|key| {
        KeyBinding::new(
            key,
            ShowContextMenu {
                key: SharedString::new_static(key),
            },
            Some(KEY_CONTEXT),
        )
    });
    cx.bind_keys(bindings);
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
        let selected = !state.selected_range().is_empty();
        // The group of the click took the focus first. Its view now shows the
        // editor that commands read the selection from.
        self.settle_views(window, cx);
        // Availability of Cut and Copy reads it before the next frame would.
        (self.platform.shell_mut()).set_text_selected(document, selected);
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
            (self.menu_target.clone()).and_then(|context| {
                let position = self.selected_item_position(&context)?;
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
        match self.platform.view_content(view)? {
            ViewContent::Tree(tree) if tree.follows.is_some() => {
                Some((ViewTarget::View(view.clone()), tree.selected?))
            }
            _ => None,
        }
    }

    /// Below the node or row of `context` that its view has selected, as the
    /// last frame drew it.
    fn selected_item_position(&self, context: &MenuContext) -> Option<Point<Pixels>> {
        let view = context.view()?;
        let id = match (context, self.platform.view_content(view)?) {
            (MenuContext::TreeNode(_), ViewContent::Tree(tree)) => {
                format!("view.{view}.node.{}", tree.selected?)
            }
            (MenuContext::ListRow(_), ViewContent::Table(table)) => {
                format!("view.{view}.row.{}", table.selected?)
            }
            _ => return None,
        };
        self.drawn_position(&id)
    }

    /// Below the left end of element `id` as the last frame drew it, if it
    /// was visible.
    fn drawn_position(&self, id: &str) -> Option<Point<Pixels>> {
        let frame = self.frame.borrow();
        let node = frame.nodes.iter().find(|node| node.id == id)?;
        let visible = node.visible?;
        Some(gpui::point(
            px(visible.x + 16.),
            px(visible.y + visible.height),
        ))
    }

    /// Shows the items of `context` with their commands' availability at
    /// `position`, replacing a menu already open. A context without items
    /// opens nothing. A pointer menu runs against its original source position.
    pub(super) fn open_context_menu(
        &mut self,
        context: MenuContext,
        position: Point<Pixels>,
        origin: Option<MenuOrigin>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.context_rows(&context, origin);
        if rows.is_empty() {
            return;
        }
        let id = format!("context.{}", context.name());
        let previous = window.focused(cx).unwrap_or_else(|| self.focus.clone());
        let (owner, frame) = (cx.weak_entity(), Rc::clone(&self.frame));
        let context_focus = previous.clone();
        let hints = rows
            .iter()
            .map(|row| (row.disabled.clone(), row.chord.clone()))
            .collect();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let menu = menu.action_context(context_focus).min_w(px(230.));
            let mut last_group = None;
            rows.into_iter().fold(menu, |menu, row| {
                let menu = match last_group.replace(row.group) {
                    Some(last) if last != row.group => menu.separator(),
                    _ => menu,
                };
                menu.item(row.item(owner.clone(), Rc::clone(&frame)))
            })
        });
        let dismissed = cx.subscribe_in(&menu, window, |this, menu, _: &DismissEvent, _, cx| {
            if (this.context_menu.as_ref()).is_some_and(|shown| &shown.menu == menu) {
                let shown = this.context_menu.take().expect("checked above");
                (this.platform.shell_mut().trace_mut()).record("context_menu.closed", shown.id);
                cx.notify();
            }
        });
        menu.focus_handle(cx).focus(window, cx);
        (self.platform.shell_mut().trace_mut()).record("context_menu.opened", &id);
        self.context_menu = Some(ShownContextMenu {
            menu,
            position,
            id,
            previous,
            context,
            origin,
            hints,
            _dismissed: dismissed,
        });
        cx.notify();
    }

    /// Dismisses a popup whose commands no longer have the reasons it shows.
    pub(super) fn dismiss_stale_context_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(shown) = &self.context_menu else {
            return;
        };
        let current = self
            .context_rows(&shown.context, shown.origin)
            .into_iter()
            .map(|row| (row.disabled, row.chord));
        if current.ne(shown.hints.iter().cloned()) {
            let shown = self.context_menu.take().expect("open popup");
            self.platform
                .shell_mut()
                .trace_mut()
                .record("context_menu.closed", shown.id);
            shown.previous.focus(window, cx);
        }
    }

    fn context_rows(&self, context: &MenuContext, origin: Option<MenuOrigin>) -> Vec<ContextRow> {
        let contributions = self.platform.contributions();
        let name = context.name();
        let scope = match context {
            MenuContext::Editor | MenuContext::Text => Scope::Editor,
            _ => Scope::Workbench,
        };
        let (clicked, gutter_args) = match origin {
            Some(MenuOrigin::Editor(document, point)) => (Some((document, point)), None),
            Some(MenuOrigin::Gutter(click)) => (None, Some(serde_json::json!(click))),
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
                    let rows = choices.into_iter().map(|choice| ContextRow {
                        id: format!("{id}.{}", choice.id),
                        title: choice.label,
                        chord: String::new(),
                        command: item.command.clone(),
                        args: Some(choice.args),
                        disabled: choice.unavailable,
                        selected: choice.selected,
                        group: item.order.div_euclid(100),
                        clicked: None,
                    });
                    return rows.collect();
                }
                let args = gutter_args.clone().or_else(|| item.args.clone());
                let disabled = self
                    .platform
                    .command_disabled_reason(&item.command, args.as_ref());
                if disabled.is_some()
                    && self.platform.command_hidden_when_unavailable(&item.command)
                {
                    return Vec::new();
                }
                vec![ContextRow {
                    id,
                    title: item.title.clone(),
                    chord: self
                        .keymap
                        .chord(scope, &item.command, item.args.as_ref())
                        .or_else(|| item.key.clone())
                        .map(|chord| chord.display())
                        .unwrap_or_default(),
                    command: item.command.clone(),
                    disabled,
                    args,
                    selected: false,
                    group: item.order.div_euclid(100),
                    clicked,
                }]
            })
            .collect()
    }

    /// The open context menu, drawn above everything at its position.
    pub(super) fn render_context_menu(&self) -> Option<impl IntoElement + use<>> {
        let shown = self.context_menu.as_ref()?;
        let label = shown.id.clone();
        Some(
            deferred(
                anchored()
                    .position(shown.position)
                    .snap_to_window_with_margin(px(8.))
                    .child(div().relative().child(shown.menu.clone()).child(
                        Probe::new(shown.id.clone(), Role::Menu, label).element(&self.frame),
                    )),
            )
            .with_priority(gpui::base::POPUP_PRIORITY),
        )
    }
}

impl ContextRow {
    /// Shows the title, shortcut and any disabled reason. An enabled item runs
    /// its command when clicked or confirmed.
    fn item(self, owner: WeakEntity<Workbench>, frame: SharedFrame) -> PopupMenuItem {
        let ContextRow {
            id,
            title,
            chord,
            command,
            args,
            disabled,
            selected,
            group: _,
            clicked,
        } = self;
        let enabled = disabled.is_none();
        let control = id.clone();
        PopupMenuItem::element(move |_, _| {
            div()
                .relative()
                .w_full()
                .flex()
                .justify_between()
                .gap_6()
                .items_center()
                .child(title.clone())
                .when_some(disabled.clone(), |row, reason| {
                    row.child(
                        div()
                            .relative()
                            .text_xs()
                            .text_color(text_muted())
                            .child(reason.clone())
                            .child(
                                Probe::new(format!("{id}.reason"), Role::Text, reason)
                                    .element(&frame),
                            ),
                    )
                })
                .child(div().text_color(text_muted()).child(chord.clone()))
                .child(
                    Probe::new(id.clone(), Role::MenuItem, title.clone())
                        .selected(selected)
                        .disabled_reason(disabled.clone())
                        .element(&frame),
                )
        })
        .checked(selected)
        .disabled(!enabled)
        .on_click(move |_, window, cx| {
            let _ = owner.update(cx, |this, cx| {
                this.activated(&control);
                if let Some((document, point)) = clicked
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
                this.execute(&command, args.as_ref(), window, cx);
            });
        })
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
            workbench.read_with(cx, |workbench, _| workbench.context_menu.is_some())
        };
        assert!(open(cx));
        cx.simulate_keystrokes(window, "escape");
        cx.run_until_parked();
        assert!(!open(cx), "Escape did not reach the menu");
    }
}
