//! The docks around the documents, with their tabs and dividers. Each dock is a
//! resizable panel of the component library.

use super::carry::{Carried, CarriedView, Zone};
use super::*;
use crate::views::EnteredPane;
use gpui::{
    Anchor,
    component::{ResizablePanel, ResizableState, h_resizable, resizable_panel, v_resizable},
};
use retrowork_platform::{
    DockLayout, FieldValue,
    core::{
        COMMAND_SHOW_ON_RIGHT, COMMAND_SHOW_PANEL, COMMAND_TOGGLE_BOTTOM_DOCK,
        COMMAND_TOGGLE_RIGHT_DOCK,
    },
};

/// The size of each dock of [`ViewLocation::DOCKS`], or `None` while it is
/// hidden or has no views.
pub(in crate::workbench) type ShownDocks = [Option<f32>; ViewLocation::DOCKS.len()];

/// A dock's panel in a resizable group.
#[derive(Clone, Copy)]
struct DockPanel {
    location: ViewLocation,
    size: f32,
    least: f32,
    most: f32,
}

impl DockPanel {
    /// The dock at `location` in a group in which the docks and documents share
    /// `available` pixels. All sizes are as they would be at a scale of 100%.
    fn new(layout: &DockLayout, location: ViewLocation, available: f32) -> Self {
        let (least, most) = DockLayout::limits(location, available);
        Self {
            location,
            size: layout.size(location).unwrap_or(least).clamp(least, most),
            least,
            most,
        }
    }
}

/// The corner of a list that is at its button in the tabs of the dock at
/// `location`: the list goes to where the window has room for it.
fn list_side(location: ViewLocation) -> Anchor {
    match location {
        ViewLocation::Bottom => Anchor::BottomLeft,
        ViewLocation::Right => Anchor::TopRight,
        _ => Anchor::TopLeft,
    }
}

impl Workbench {
    /// Whether the dock at `location` is on screen.
    pub(super) fn is_dock_shown(&self, location: ViewLocation) -> bool {
        let shell = self.platform.shell();
        shell.layout().is_visible(location) && shell.active_view(location).is_some()
    }

    pub(super) fn shown_docks(&self) -> ShownDocks {
        ViewLocation::DOCKS.map(|location| {
            (self.is_dock_shown(location))
                .then(|| self.platform.shell().layout().size(location))
                .flatten()
        })
    }

    /// The left dock, the documents above the bottom dock, and the right dock.
    /// A dock that is hidden or has no views is left out.
    pub(super) fn render_docks(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let layout = self.platform.shell().layout().clone();
        let viewport = window.viewport_size();
        let width = unscaled(viewport.width);
        let height = unscaled(
            self.dock_height
                .unwrap_or_else(|| viewport.height - px(CHROME_HEIGHT)),
        );
        let epoch = self.dock_epoch;

        let center = self.render_center(window, cx).into_any_element();
        let column = if self.is_dock_shown(ViewLocation::Bottom) {
            let panel = DockPanel::new(&layout, ViewLocation::Bottom, height);
            let bottom = self.dock_panel(ViewLocation::Bottom, window, cx);
            // The documents keep what the bottom dock may not take.
            let documents = (height - panel.most).max(MIN_DOCUMENT_SIZE);
            v_resizable(("dock-rows", epoch))
                .child(
                    resizable_panel()
                        .size_range(px(documents)..Pixels::MAX)
                        .child(center),
                )
                .child(self.sized_dock(panel, bottom, cx))
                .on_resize(self.divider_released(vec![panel], cx))
                .into_any_element()
        } else {
            center
        };

        let left = self.render_left_dock(&layout, height, window, cx);
        let show_right = self.is_dock_shown(ViewLocation::Right);
        if left.is_none() && !show_right {
            return column;
        }
        let mut columns = h_resizable(("dock-columns", epoch));
        let mut panels = Vec::new();
        let mut free = width;
        if let Some(left) = left {
            let panel = DockPanel::new(&layout, ViewLocation::Left, width);
            free -= panel.size;
            columns = columns.child(self.sized_dock(panel, left, cx));
            panels.push(panel);
        }
        let documents = resizable_panel()
            .size_range(px(MIN_DOCUMENT_SIZE)..Pixels::MAX)
            .child(column);
        columns = columns.child(documents);
        if show_right {
            let mut panel = DockPanel::new(&layout, ViewLocation::Right, width);
            // A window can be too narrow for both side docks at their sizes.
            panel.size = panel.size.min(free - MIN_DOCUMENT_SIZE).max(panel.least);
            let right = self.dock_panel(ViewLocation::Right, window, cx);
            columns = columns.child(self.sized_dock(panel, right, cx));
            panels.push(panel);
        }
        columns
            .on_resize(self.divider_released(panels, cx))
            .into_any_element()
    }

    /// The panes of the left dock, the upper above the lower when both are
    /// shown. `None` while neither is. While a view is carried, one pane shows
    /// where the other one will be.
    fn render_left_dock(
        &mut self,
        layout: &DockLayout,
        height: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let mut pane = |location| {
            (self.is_dock_shown(location)).then(|| self.dock_panel(location, window, cx))
        };
        let (upper, lower) = match (pane(ViewLocation::Left), pane(ViewLocation::LeftLower)) {
            (Some(upper), Some(lower)) => (upper, lower),
            (None, None) => return None,
            (Some(pane), None) => {
                let zone = self.view_zone(ViewLocation::LeftLower, Zone::Bottom, cx);
                return Some(over(pane, zone));
            }
            (None, Some(pane)) => {
                let zone = self.view_zone(ViewLocation::Left, Zone::Top, cx);
                return Some(over(pane, zone));
            }
        };
        let panel = DockPanel::new(layout, ViewLocation::LeftLower, height);
        Some(
            v_resizable(("dock-left-rows", self.dock_epoch))
                .child(
                    resizable_panel()
                        .size_range(px(panel.least)..Pixels::MAX)
                        .child(upper),
                )
                .child(self.sized_dock(panel, lower, cx))
                .on_resize(self.divider_released(vec![panel], cx))
                .into_any_element(),
        )
    }

    /// The tabs and the front view of the dock at `location`, observed as
    /// `dock.<location>` so that its laid-out size can be read from the
    /// semantic snapshot.
    fn dock_panel(
        &mut self,
        location: ViewLocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = location.as_str();
        let views: Vec<(ViewId, String)> = (self.platform.shell().docked_views(location))
            .into_iter()
            .map(|view| (view.id.clone(), view.title.clone()))
            .collect();
        let active = self.platform.shell().active_view(location).cloned();
        let selected = (views.iter().position(|(id, _)| Some(id) == active.as_ref()))
            .zip(active.as_ref().map(ViewId::as_str));
        let strip = self.tab_strip(name, selected);
        let tabs: Vec<_> = (views.into_iter())
            .map(|(id, title)| {
                let front = active.as_ref() == Some(&id);
                self.dock_tab(location, id, &title, front, cx)
            })
            .collect();
        // The buttons of a pane, and those of the source in it.
        let shown = (active.as_ref()).map(|pane| self.platform.shell().view_in_pane(pane));
        let of_source = shown.clone().filter(|view| Some(view) != active.as_ref());
        let [mut buttons, words] = [false, true].map(|in_words| {
            (active.iter().chain(&of_source))
                .flat_map(|view| self.view_actions(view, in_words, location, cx))
                .collect::<Vec<_>>()
        });
        let more = match location {
            ViewLocation::Bottom => {
                let toggle = COMMAND_TOGGLE_BOTTOM_DOCK;
                let hide = self.hide_button(location, IconName::ChevronDown, toggle, cx);
                buttons.push(hide.into_any_element());
                Some(COMMAND_SHOW_PANEL)
            }
            ViewLocation::Right => {
                let toggle = COMMAND_TOGGLE_RIGHT_DOCK;
                let hide = self.hide_button(location, IconName::ChevronRight, toggle, cx);
                buttons.push(hide.into_any_element());
                Some(COMMAND_SHOW_ON_RIGHT)
            }
            _ => None,
        };
        // Those that can be shown there; the ones with a tab are checked.
        let more = more.map(|command| {
            let id = format!("dock.{name}.more");
            self.tab_list(id, "All panels", command, list_side(location), cx)
        });
        let strip = strip.children(tabs);
        let content = shown.and_then(|view| {
            let content = self.platform.view_content(&view)?;
            Some(self.render_content(
                format!("view.{view}"),
                ViewTarget::View(view),
                content,
                window,
                cx,
            ))
        });
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(surface())
            .capture_any_mouse_down(cx.listener(move |this, _: &MouseDownEvent, _, _| {
                this.platform.shell_mut().use_dock(location);
            }))
            .track_focus(&self.dock_focus[&location])
            // A click that nothing here takes gives the keyboard to the window as elsewhere.
            .on_any_mouse_down(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                if !window.default_prevented() {
                    this.focus.focus(window, cx);
                    window.prevent_default();
                }
            }))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .child(strip.flex_initial().min_w_0())
                    .children(more)
                    // The buttons get what the tabs leave. Those without room
                    // go to a second line, which is not shown. A tab that is
                    // let go here comes after the last one.
                    .child(Self::takes_views(
                        Self::beside_tabs()
                            .flex_1()
                            .min_w_0()
                            .flex_wrap()
                            .justify_end()
                            .overflow_hidden()
                            .children(buttons),
                        location,
                        None,
                        cx,
                    )),
            )
            // Words are too wide to stand beside the tabs of a narrow dock, where they can
            // also need more than one line.
            .when(!words.is_empty(), |dock| {
                let lines = Self::beside_tabs().h_auto().flex_none().flex_wrap();
                dock.child(lines.px_1().py_0p5().gap_1().children(words))
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .children(content)
                    .children(self.view_zone(location, Zone::Whole, cx)),
            )
            .child(
                Probe::new(format!("dock.{name}"), Role::Dock, format!("{name} dock"))
                    .element(&self.frame),
            )
            .into_any_element()
    }

    /// The tab of `view` in the dock at `location`. The pointer can carry it to
    /// another place; a middle click closes it. Outside the left dock, which is
    /// narrow, the `front` one has a button that closes it too.
    fn dock_tab(
        &self,
        location: ViewLocation,
        view: ViewId,
        title: &str,
        front: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let name = location.as_str();
        let element_id = format!("dock.{name}.tab.{view}");
        let clicked = view.clone();
        let tab = self
            .tab(element_id.clone(), title, None, front, true)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.activated(&element_id);
                if this.shutdown.is_some() {
                    return;
                }
                this.platform.activate_view(&clicked);
                this.enter_pane(&clicked, window, cx);
                this.after_change(window, cx);
            }));
        let tab = Self::carried(tab, CarriedView(view.clone()), Carried::View, title, cx);
        let tab = Self::takes_views(tab, location, Some(view.clone()), cx);
        let closed = view.clone();
        let has_button = front && matches!(location, ViewLocation::Bottom | ViewLocation::Right);
        let button = has_button.then(|| {
            self.tab_close_button(
                format!("dock.{name}.close"),
                format!("Close {title}"),
                cx,
                move |this| this.platform.close_view(&closed),
            )
        });
        let pointed = view.clone();
        tab.on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                this.panel_right_clicked(&pointed, event.position, window, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                if this.shutdown.is_none() {
                    this.platform.close_view(&view);
                    this.after_change(window, cx);
                }
            }),
        )
        .children(button)
    }

    /// Asks for the keyboard to go where the user works in `view`: its tree, its
    /// field or its text. A pane that draws what takes the keyboard itself gets
    /// it then. Other panes are left as a click into an empty place leaves them.
    pub(in crate::workbench) fn enter_pane(&mut self, pane: &ViewId, window: &Window, cx: &App) {
        self.entered_pane = None;
        let view = &self.platform.shell().view_in_pane(pane);
        let Some(content) = self.platform.view_content(view) else {
            return;
        };
        let target = match content {
            ViewContent::Tree(tree)
            | ViewContent::TreeForm(tree, _)
            | ViewContent::TreeText(tree, _)
            | ViewContent::TreeMarkdown(tree, _) => {
                // A tree without rows has nothing to move in, so a field
                // above it comes first.
                let empty = tree.roots.is_empty();
                let field = (tree.bar.iter().flat_map(|bar| &bar.fields))
                    .find(|field| matches!(field.value, FieldValue::Text { .. }));
                if let Some(field) = field.filter(|_| empty) {
                    let shell = self.platform.shell_mut();
                    shell.request_field(view.clone(), field.id.clone());
                    return;
                }
                if empty && tree.input.is_some() {
                    FocusTarget::ViewInput(view.clone())
                } else {
                    FocusTarget::ViewTree(view.clone())
                }
            }
            ViewContent::InputText(_, Some(_))
            | ViewContent::InputForm(..)
            | ViewContent::Table(TableModel {
                filter: Some(_), ..
            }) => FocusTarget::ViewInput(view.clone()),
            ViewContent::Text(_)
            | ViewContent::InputText(_, None)
            | ViewContent::EditPreview(_) => FocusTarget::ViewText(view.clone()),
            ViewContent::Native(_)
            | ViewContent::ComponentTable(_)
            | ViewContent::TableText(..)
            | ViewContent::Markdown(_) => {
                self.entered_pane = Some(EnteredPane::new(format!("view.{view}"), window, cx));
                return;
            }
            _ => return,
        };
        self.platform.shell_mut().request_focus(target);
    }

    /// A part of a row of tabs beside the tabs themselves.
    pub(super) fn beside_tabs() -> Div {
        div()
            .h(px(TAB_STRIP_HEIGHT))
            .flex()
            .items_center()
            .bg(chrome())
            .border_b_1()
            .border_color(border())
    }

    /// The button `id` after the tabs of a dock or an editor group, which lists
    /// what `command` can bring to the front there.
    pub(super) fn tab_list(
        &self,
        id: String,
        title: &str,
        command: &'static str,
        side: Anchor,
        cx: &mut Context<Self>,
    ) -> Div {
        let command = CommandId::literal(command);
        let choices = self.platform.command_choices(&command).unwrap_or_default();
        let button = self.choice_button(
            id,
            IconName::Ellipsis,
            None,
            title.to_owned(),
            command,
            choices,
            side,
            cx,
        );
        Self::beside_tabs().flex_none().px_1().child(button)
    }

    /// A button of a dock or an editor group that lists the `choices` of `command`. It
    /// shows `words` if there are any, else `icon`. `side` is the corner of the list that
    /// is at the button.
    #[allow(clippy::too_many_arguments)]
    fn choice_button(
        &self,
        id: String,
        icon: IconName,
        words: Option<String>,
        title: String,
        command: CommandId,
        choices: Vec<Choice>,
        side: Anchor,
        cx: &mut Context<Self>,
    ) -> Div {
        let items = self.choice_items(id.clone(), command, choices, Scope::Workbench, cx);
        let button = Button::new(eid(id.clone()))
            .xsmall()
            .map(|button| match &words {
                Some(words) => button.outline().label(words.clone()).dropdown_caret(true),
                None => button.ghost().icon(Icon::new(icon)),
            })
            .tooltip(title.clone())
            .dropdown_menu_with_anchor(side, move |menu, window, _| {
                let height = window.viewport_size().height - px(CHROME_HEIGHT);
                items(menu.scrollable(true).max_h(height))
            });
        let mut probe = Probe::new(id, Role::Button, title);
        if let Some(words) = words {
            probe = probe.value(words);
        }
        div()
            .relative()
            .flex_none()
            .child(button)
            .child(probe.element(&self.frame))
    }

    /// The button that hides the dock at `location` with its command `toggle`.
    fn hide_button(
        &self,
        location: ViewLocation,
        icon: IconName,
        toggle: &'static str,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let command = CommandId::literal(toggle);
        let mut tip = "Hide the dock".to_owned();
        if let Some(chord) = self.keymap.chord(Scope::Workbench, &command, None) {
            tip.push_str(&format!(" ({})", chord.display()));
        }
        let id = format!("dock.{}.hide", location.as_str());
        self.icon_button(id, icon, tip, cx, move |this, window, cx| {
            this.execute(&command, None, window, cx);
        })
    }

    /// The buttons of `view` that show an icon, for the end of the row of tabs of its
    /// dock, or those that show words, for the line below it.
    fn view_actions(
        &self,
        view: &ViewId,
        in_words: bool,
        location: ViewLocation,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let contributions = self.platform.contributions();
        (contributions.view_actions(view).into_iter())
            .filter(|action| action.in_words == in_words)
            .filter_map(|action| {
                let (command, args) = (action.command.clone(), action.args.clone());
                let mut tip = contributions.command(&command)?.title.clone();
                if let Some(choices) = self.platform.command_choices(&command) {
                    let icon = toolbar::icon_named(&action.icon)?;
                    let (id, side) = (action.control(), list_side(location));
                    let chosen = choices.iter().find(|choice| choice.selected);
                    let words = in_words.then(|| {
                        (self.platform.command_description(&command))
                            .or_else(|| Some(chosen?.label.clone()))
                            .unwrap_or_else(|| tip.clone())
                    });
                    let button =
                        self.choice_button(id, icon, words, tip, command, choices, side, cx);
                    return Some(button.into_any_element());
                }
                if let Some(chord) = self.keymap.chord(Scope::Workbench, &command, args.as_ref()) {
                    tip.push_str(&format!(" ({})", chord.display()));
                }
                let disabled = (self.platform).command_disabled_reason(&command, args.as_ref());
                if let Some(reason) = &disabled {
                    tip.push_str(&format!(": {reason}"));
                }
                let control = action.control();
                let enabled = disabled.is_none();
                let on = self.platform.command_checked(&command) == Some(true);
                let words = in_words.then(|| {
                    let title = || contributions.command(&command).map(|it| it.title.clone());
                    (self.platform.command_description(&command)).or_else(title)
                });
                let run = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    if enabled {
                        this.execute(&command, args.as_ref(), window, cx);
                    }
                };
                let button = match words {
                    Some(words) => self.word_button(control, words?, tip, disabled, cx, run),
                    None => {
                        let icon = toolbar::icon_named(&action.icon)?;
                        self.icon_button(control, icon, tip, cx, run)
                    }
                };
                let button = (button.when(!enabled, |button| button.opacity(0.4)))
                    .when(on, |button| {
                        button.bg(selection()).text_color(selection_text())
                    });
                Some(button.into_any_element())
            })
            .collect()
    }

    /// The panel of a dock that keeps its own size, with `content`.
    fn sized_dock(
        &self,
        panel: DockPanel,
        content: AnyElement,
        cx: &Context<Self>,
    ) -> ResizablePanel {
        let owner = cx.weak_entity();
        let measured = div()
            .size_full()
            .on_prepaint(move |bounds, window, cx| {
                let resized = (owner.read_with(cx, |this, _| !this.resized_docks.is_empty()))
                    .unwrap_or_default();
                if resized {
                    let owner = owner.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = owner.update(cx, |this, _| this.dock_laid_out(panel, bounds.size));
                    });
                }
            })
            .child(content);
        resizable_panel()
            .size(px(panel.size))
            .size_range(px(panel.least)..px(panel.most))
            .fixed()
            .child(measured)
    }

    /// What happens when the user lets go of a divider between `panels`. Their
    /// new sizes are read once they are laid out: the sizes the group reports
    /// now can be those of an earlier frame.
    fn divider_released(
        &self,
        panels: Vec<DockPanel>,
        cx: &Context<Self>,
    ) -> impl Fn(&Entity<ResizableState>, &mut Window, &mut App) + 'static {
        let owner = cx.weak_entity();
        move |_, _, cx| {
            let _ = owner.update(cx, |this, cx| {
                this.resized_docks = (panels.iter())
                    .map(|panel| (panel.location, panel.size))
                    .collect();
                cx.notify();
            });
        }
    }

    /// Tells the platform the size of a dock that a divider gave a new one.
    fn dock_laid_out(&mut self, panel: DockPanel, size: gpui::Size<Pixels>) {
        let Some(before) = self.resized_docks.remove(&panel.location) else {
            return;
        };
        let size = unscaled(match panel.location {
            ViewLocation::Left | ViewLocation::Right => size.width,
            _ => size.height,
        });
        if (size - before).abs() < 0.5 {
            return;
        }
        self.activated(&format!("dock.{}.divider", panel.location.as_str()));
        self.platform.set_dock_size(panel.location, size);
        self.seen_docks = self.shown_docks();
    }
}

/// `pane` with `zone` drawn over a part of it.
fn over(pane: AnyElement, zone: Option<Div>) -> AnyElement {
    div()
        .relative()
        .size_full()
        .child(pane)
        .children(zone)
        .into_any_element()
}
