//! Workbench layout and chrome.

use std::collections::HashSet;

use super::*;
use gpui::component::{
    ActiveTheme as _, Disableable as _, ElementExt as _, ResizableState, Size,
    button::Button,
    h_resizable,
    menu::{DropdownMenu as _, PopupMenuItem},
    resizable_panel,
    spinner::Spinner,
    v_resizable,
};
use retrowork_platform::{Choice, DockLayout, StatusAction};
mod components;
mod content;
pub(super) use components::{ComponentTable, ComponentTree};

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

/// What one clickable row of an open menu shows and runs.
struct MenuRow {
    element_id: String,
    /// The contributed control recorded as operated when the row is clicked.
    control: String,
    title: String,
    /// The shortcut shown at the right; empty for none.
    chord: String,
    command: CommandId,
    args: Option<Value>,
    /// Why the command cannot run now, if it cannot.
    disabled: Option<String>,
}

impl Workbench {
    fn render_menu_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let contributions = self.platform.contributions();
        let menus: Vec<(MenuId, String)> = contributions
            .menus()
            .into_iter()
            .filter(|menu| !contributions.menu_items(&menu.id).is_empty())
            .map(|menu| (menu.id.clone(), menu.title.clone()))
            .collect();
        div()
            .h(px(MENU_BAR_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .px_1()
            .border_b_1()
            .border_color(border_light())
            .capture_any_mouse_down(cx.listener(Self::remember_menu_focus))
            .children(menus.into_iter().map(|(id, title)| {
                let open = self.open_menu.as_ref() == Some(&id);
                let element_id = format!("menu.{id}");
                div()
                    .id(eid(element_id.clone()))
                    .relative()
                    .h_full()
                    .px_2()
                    .flex()
                    .items_center()
                    .map(|this| {
                        if open {
                            this.bg(selection()).text_color(selection_text())
                        } else {
                            this.hover(|style| style.bg(hover()))
                        }
                    })
                    .on_click(cx.listener({
                        let id = id.clone();
                        move |this, _: &ClickEvent, _, cx| {
                            this.open_menu =
                                (this.open_menu.as_ref() != Some(&id)).then(|| id.clone());
                            this.menu_from_status = false;
                            cx.notify();
                        }
                    }))
                    .on_hover(cx.listener({
                        let id = id.clone();
                        move |this, hovered: &bool, _, cx| {
                            // With a menu open, moving along the bar switches menus.
                            if *hovered
                                && !this.menu_from_status
                                && this.open_menu.as_ref().is_some_and(|open| open != &id)
                            {
                                this.open_menu = Some(id.clone());
                                cx.notify();
                            }
                        }
                    }))
                    .child(title.clone())
                    .child(
                        Probe::new(element_id, Role::Menu, title)
                            .selected(open)
                            .element(&self.frame),
                    )
            }))
    }

    /// Reports whether a menu action can run, including Exit during the shutdown wait.
    fn menu_disabled_reason(&self, command: &CommandId, args: Option<&Value>) -> Option<String> {
        if self.can_repeat_quit(command) {
            return None;
        }
        self.platform.command_disabled_reason(command, args)
    }

    /// The open menu's popup over a backdrop that swallows outside clicks.
    fn render_open_menu(
        &self,
        left: f32,
        scope: Scope,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let menu = self.open_menu.clone()?;
        let contributions = self.platform.contributions();
        let mut rows = Vec::new();
        for item in contributions.menu_items(&menu) {
            let element_id = format!("menu.{menu}.{}", item.id);
            let chord = self
                .keymap
                .chord(scope, &item.command, item.args.as_ref())
                .map(|chord| chord.display())
                .unwrap_or_default();
            let (command, args) = (item.command.clone(), item.args.clone());
            let disabled = self.menu_disabled_reason(&command, args.as_ref());
            if disabled.is_some() && self.platform.command_hidden_when_unavailable(&command) {
                continue;
            }
            let Some(choices) = self.platform.command_choices(&command) else {
                rows.push(self.menu_row(
                    MenuRow {
                        element_id: element_id.clone(),
                        control: element_id,
                        title: item.title.clone(),
                        chord,
                        command,
                        args,
                        disabled,
                    },
                    cx,
                ));
                continue;
            };
            // A choosing command lists its choices under its title; the
            // selected one is marked.
            let current = (choices.iter().find(|choice| choice.selected))
                .map(|choice| choice.label.clone())
                .unwrap_or_default();
            rows.push(
                div()
                    .relative()
                    .h(px(22.))
                    .px_3()
                    .flex()
                    .items_center()
                    .text_color(text_muted())
                    .child(item.title.clone())
                    .child(
                        Probe::new(element_id.clone(), Role::MenuItem, item.title.clone())
                            .value(current)
                            .disabled_reason(disabled.clone())
                            .element(&self.frame),
                    )
                    .into_any_element(),
            );
            for (id, choice) in choice_ids(&choices).into_iter().zip(choices) {
                let mark = if choice.selected { "✓" } else { " " };
                rows.push(
                    self.menu_row(
                        MenuRow {
                            element_id: format!("{element_id}.{id}"),
                            control: element_id.clone(),
                            title: format!("{mark}  {}", choice.label),
                            chord: self
                                .keymap
                                .chord(scope, &command, Some(&choice.args))
                                .map(|chord| chord.display())
                                .unwrap_or_default(),
                            command: command.clone(),
                            args: Some(choice.args),
                            disabled: disabled.clone(),
                        },
                        cx,
                    ),
                );
            }
        }
        Some(
            div()
                .id("menu-backdrop")
                .absolute()
                .top(px(if self.menu_from_status {
                    0.
                } else {
                    MENU_BAR_HEIGHT
                }))
                .left_0()
                .right_0()
                .bottom_0()
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        this.open_menu = None;
                        if let Some(previous) = this.focus_before_menu.take() {
                            previous.focus(window, cx);
                        }
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .absolute()
                        .map(|popup| {
                            if self.menu_from_status {
                                popup.bottom(px(STATUS_BAR_HEIGHT)).right_2()
                            } else {
                                popup.top_0().left(px(left))
                            }
                        })
                        .min_w(px(230.))
                        .py_1()
                        .bg(surface())
                        .border_1()
                        .border_color(border())
                        .shadow_md()
                        .children(rows),
                ),
        )
    }

    /// One clickable row of an open menu. Clicking it records its control as
    /// operated and runs its command with its arguments.
    fn menu_row(&self, row: MenuRow, cx: &mut Context<Self>) -> AnyElement {
        let MenuRow {
            element_id,
            control,
            title,
            chord,
            command,
            args,
            disabled,
        } = row;
        let mut probe =
            Probe::new(&element_id, Role::MenuItem, &title).disabled_reason(disabled.clone());
        if !chord.is_empty() {
            probe = probe.value(&chord);
        }
        div()
            .id(eid(element_id))
            .relative()
            .h(px(24.))
            .px_3()
            .flex()
            .items_center()
            .justify_between()
            .gap_6()
            .hover(|style| style.bg(selection()).text_color(selection_text()))
            // The backdrop closes the menu on mouse down; an item must
            // survive until its click completes.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                if this.menu_disabled_reason(&command, args.as_ref()).is_some() {
                    this.open_menu = None;
                    if let Some(previous) = this.focus_before_menu.take() {
                        previous.focus(window, cx);
                    }
                    cx.notify();
                    return;
                }
                this.activated(&control);
                this.execute(&command, args.as_ref(), window, cx);
            }))
            .when_some(disabled.clone(), |style, reason| {
                style
                    .text_color(text_muted())
                    .tooltip(move |window, cx| Tooltip::new(reason.clone()).build(window, cx))
            })
            .child(title)
            .child(div().text_color(text_muted()).child(chord))
            .child(probe.element(&self.frame))
            .into_any_element()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let items = self
            .platform
            .contributions()
            .toolbar()
            .into_iter()
            .map(|item| {
                let element_id = format!("toolbar.{}", item.id);
                let (command, args) = (item.command.clone(), item.args.clone());
                let disabled = self
                    .platform
                    .command_disabled_reason(&command, args.as_ref());
                if let Some(choices) = self.platform.command_choices(&command) {
                    return self
                        .render_selector(element_id, &item.title, command, choices, disabled, cx)
                        .into_any_element();
                }
                div()
                    .id(eid(element_id.clone()))
                    .relative()
                    .h(px(22.))
                    .px_2()
                    .flex()
                    .items_center()
                    .rounded(px(3.))
                    .border_1()
                    .border_color(border_light())
                    .bg(surface())
                    .hover(|style| style.bg(hover()).border_color(accent()))
                    .active(|style| style.bg(chrome_dark()))
                    .on_click(cx.listener({
                        let control = element_id.clone();
                        move |this, _: &ClickEvent, window, cx| {
                            this.activated(&control);
                            this.execute(&command, args.as_ref(), window, cx);
                        }
                    }))
                    .when_some(disabled.clone(), |style, reason| {
                        style.text_color(text_muted()).tooltip(move |window, cx| {
                            Tooltip::new(reason.clone()).build(window, cx)
                        })
                    })
                    .child(item.title.clone())
                    .child(
                        Probe::new(element_id, Role::Button, item.title.clone())
                            .disabled_reason(disabled)
                            .element(&self.frame),
                    )
                    .into_any_element()
            });
        div()
            .min_h(px(TOOLBAR_HEIGHT))
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_2()
            .py(px(4.))
            .border_b_1()
            .border_color(border())
            .children(items)
    }

    /// A toolbar button of a choosing command: it shows the selected choice
    /// and opens the component library's dropdown menu of all of them.
    /// Picking one runs the command with that choice's arguments.
    fn render_selector(
        &self,
        element_id: String,
        title: &str,
        command: CommandId,
        choices: Vec<Choice>,
        disabled: Option<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let current = (choices.iter().find(|choice| choice.selected))
            .map_or_else(|| title.to_owned(), |choice| choice.label.clone());
        let owner = cx.weak_entity();
        let frame = Rc::clone(&self.frame);
        let control = element_id.clone();
        let button = Button::new(eid(element_id.clone()))
            .xsmall()
            .outline()
            .label(format!("{current} ▾"))
            .disabled(disabled.is_some())
            .dropdown_menu(move |menu, _, _| {
                choices
                    .iter()
                    .zip(choice_ids(&choices))
                    .fold(menu, |menu, (choice, id)| {
                        let id = format!("{control}.{id}");
                        let label = choice.label.clone();
                        let frame = Rc::clone(&frame);
                        let (owner, command, args) =
                            (owner.clone(), command.clone(), choice.args.clone());
                        let control = control.clone();
                        let selected = choice.selected;
                        menu.item(
                            PopupMenuItem::element(move |_, _| {
                                div().relative().child(label.clone()).child(
                                    Probe::new(id.clone(), Role::MenuItem, label.clone())
                                        .selected(selected)
                                        .element(&frame),
                                )
                            })
                            .checked(selected)
                            .on_click(move |_, window, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.activated(&control);
                                    this.execute(&command, Some(&args), window, cx);
                                });
                            }),
                        )
                    })
            });
        div()
            .id(eid(format!("{element_id}.selector")))
            .relative()
            .flex()
            .items_center()
            .gap_1()
            .child(div().text_color(text_muted()).child(format!("{title}:")))
            .child(
                div().relative().child(button).child(
                    Probe::new(element_id, Role::Button, title.to_owned())
                        .value(current)
                        .disabled_reason(disabled.clone())
                        .element(&self.frame),
                ),
            )
            .when_some(disabled, |style, reason| {
                style.tooltip(move |window, cx| Tooltip::new(reason.clone()).build(window, cx))
            })
    }

    fn tab(&self, element_id: String, title: &str, selected: bool) -> Stateful<Div> {
        div()
            .id(eid(element_id.clone()))
            .relative()
            .h_full()
            .flex_none()
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .border_r_1()
            .border_color(border())
            .map(|this| {
                if selected {
                    this.bg(surface()).child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .h(px(2.))
                            .bg(accent()),
                    )
                } else {
                    this.bg(chrome_dark())
                        .text_color(text_muted())
                        .hover(|style| style.bg(hover()))
                }
            })
            .child(title.to_owned())
            .child(
                Probe::new(element_id, Role::Tab, title)
                    .selected(selected)
                    .element(&self.frame),
            )
    }

    /// The row of tabs named `key`. Tabs keep their width; what does not fit
    /// scrolls sideways with the mouse wheel. `selected` is the position and
    /// element id of the selected tab, which is scrolled into view when it
    /// changes, so that a restored or keyboard-selected tab can be seen.
    fn tab_strip(&mut self, key: &str, selected: Option<(usize, &str)>) -> Stateful<Div> {
        let strip = self.tab_strips.entry(key.to_owned()).or_default();
        if let Some((position, id)) = selected
            && strip.shown.as_deref() != Some(id)
        {
            strip.scroll.scroll_to_item(position);
            strip.shown = Some(id.to_owned());
        }
        div()
            .id(eid(format!("tabs.{key}")))
            .track_scroll(&strip.scroll)
            .overflow_x_scroll()
            .h(px(TAB_STRIP_HEIGHT))
            .flex_none()
            .flex()
            .bg(chrome())
            .border_b_1()
            .border_color(border())
    }

    fn render_dock(
        &mut self,
        location: ViewLocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let views: Vec<(ViewId, String)> = self
            .platform
            .contributions()
            .views(location)
            .into_iter()
            .map(|view| (view.id.clone(), view.title.clone()))
            .collect();
        let active = self.platform.shell().active_view(location).cloned();
        let selected = (views.iter().position(|(id, _)| Some(id) == active.as_ref()))
            .zip(active.as_ref().map(ViewId::as_str));
        let tabs = self
            .tab_strip(location.as_str(), selected)
            .children(views.into_iter().map(|(id, title)| {
                let selected = active.as_ref() == Some(&id);
                self.tab(
                    format!("dock.{}.tab.{id}", location.as_str()),
                    &title,
                    selected,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.activated(&format!("dock.{}.tab.{id}", location.as_str()));
                    if this.shutdown.is_some() {
                        return;
                    }
                    this.platform.activate_view(&id);
                    this.after_change(window, cx);
                }))
            }));
        let content = active.and_then(|view| {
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
            .size_full()
            .flex()
            .flex_col()
            .bg(surface())
            .child(tabs)
            .child(div().flex_1().min_h_0().children(content))
    }

    fn render_center(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let shell = self.platform.shell();
        let active = shell.active_document().map(|document| document.id);
        let documents: Vec<(retrowork_platform::DocumentId, String, String)> = shell
            .documents()
            .iter()
            .map(|document| {
                (
                    document.id,
                    format!("doc.tab.{}:{}", document.kind, document.resource),
                    if document.provider.can_close().is_err() {
                        format!("{} *", document.title)
                    } else {
                        document.title.clone()
                    },
                )
            })
            .collect();
        let selected = (documents
            .iter()
            .position(|(index, ..)| Some(*index) == active))
        .map(|position| (position, documents[position].1.as_str()));
        let tabs = self
            .tab_strip("doc", selected)
            .children(documents.into_iter().map(|(index, element_id, title)| {
                let close_id = format!("{element_id}.close");
                self.tab(element_id, &title, active == Some(index))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        if this.shutdown.is_some() {
                            return;
                        }
                        this.platform.activate_document(index);
                        this.after_change(window, cx);
                    }))
                    .child(
                        div()
                            .id(eid(close_id.clone()))
                            .relative()
                            .px_1()
                            .rounded(px(2.))
                            .text_color(text_muted())
                            .hover(|style| style.bg(chrome_dark()).text_color(text()))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                // Do not let the tab under the button activate.
                                cx.stop_propagation();
                                if this.shutdown.is_some() {
                                    return;
                                }
                                this.platform.close_document(index);
                                this.after_change(window, cx);
                            }))
                            .child("×")
                            .child(
                                Probe::new(close_id, Role::Button, format!("Close {title}"))
                                    .element(&self.frame),
                            ),
                    )
            }));
        let content =
            match active.and_then(|index| Some((index, self.platform.document_content(index)?))) {
                Some((index, content)) => {
                    let comparison = self.platform.shell().comparison(index).cloned();
                    let content = self.render_content(
                        "doc".to_owned(),
                        ViewTarget::Document(index),
                        content,
                        window,
                        cx,
                    );
                    if let Some(model) = comparison {
                        self.render_comparison(model, content, window, cx)
                    } else {
                        content
                    }
                }
                None => self.hint("doc", &self.no_document_hint()),
            };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(surface())
            .child(tabs)
            .child(div().flex_1().min_h_0().child(content))
    }

    /// Names the left-dock views that can open the first document.
    fn no_document_hint(&self) -> String {
        let titles: Vec<&str> = self
            .platform
            .contributions()
            .views(ViewLocation::Left)
            .into_iter()
            .filter(|view| view.opens_documents)
            .map(|view| view.title.as_str())
            .collect();
        match titles.as_slice() {
            [] => "No document is open.".to_owned(),
            [only] => format!("No document is open. Open one from {only}."),
            [rest @ .., last] => format!(
                "No document is open. Open one from {} or {last}.",
                rest.join(", ")
            ),
        }
    }

    pub(super) fn hint(&self, prefix: &str, text: &str) -> AnyElement {
        div()
            .relative()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(text_muted())
            .child(text.to_owned())
            .child(Probe::new(format!("{prefix}.empty"), Role::Text, text).element(&self.frame))
            .into_any_element()
    }

    /// Captures the menu's source context before mouse-down can move focus.
    fn remember_menu_focus(
        &mut self,
        _: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_menu.is_none() {
            self.focus_before_menu = window.focused(cx);
            self.menu_scope = Scope::focused(window);
        }
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui::component::Sizable as _;
        let status = self.platform.shell().status().to_owned();
        let items = self
            .platform
            .contributions()
            .status_entries(self.platform.shell());
        let theme = cx.theme().mode.name();
        let modules = self.platform.modules();
        let active = modules.iter().filter(|module| module.is_active()).count();
        let modules = if active == modules.len() {
            format!("{active} modules")
        } else {
            format!("{active} modules, {} not loaded", modules.len() - active)
        };
        div()
            .h(px(STATUS_BAR_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px_2()
            .border_t_1()
            .border_color(border())
            .children(items.enumerate().map(|(index, (id, label, action))| {
                let id = id.map_or_else(|| format!("status.item.{index}"), str::to_owned);
                let text = label.text;
                let (title, role) = match action {
                    Some(StatusAction::Menu(_)) => (format!("{text} ▾"), Role::Menu),
                    Some(StatusAction::Command(_)) => (text.clone(), Role::Button),
                    None => (text.clone(), Role::Text),
                };
                let tooltip = label.detail.unwrap_or_else(|| text.clone());
                div()
                    .id(eid(id.clone()))
                    .relative()
                    .flex()
                    .items_center()
                    .gap_1()
                    .max_w(gpui::relative(0.43))
                    .min_w_0()
                    .px_1()
                    .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                    .when_some(action.cloned(), |item, action| {
                        let item = item.cursor_pointer().hover(|style| style.bg(hover()));
                        match action {
                            StatusAction::Menu(menu) => item
                                .capture_any_mouse_down(cx.listener(Self::remember_menu_focus))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.activated(&format!("status.menu.{menu}"));
                                    this.menu_from_status = true;
                                    this.open_menu = Some(menu.clone());
                                    cx.notify();
                                })),
                            StatusAction::Command(command) => {
                                let control = id.clone();
                                item.on_click(cx.listener(
                                    move |this, _: &ClickEvent, window, cx| {
                                        this.activated(&control);
                                        this.execute(&command, None, window, cx);
                                    },
                                ))
                            }
                        }
                    })
                    .when(label.spinning, |item| {
                        item.child(
                            div()
                                .flex_none()
                                .child(Spinner::new().with_size(Size::XSmall)),
                        )
                    })
                    .child(div().min_w_0().truncate().child(title))
                    .child(Probe::new(id, role, text).element(&self.frame))
            }))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .px_1()
                    .truncate()
                    .child(status.clone())
                    .child(Probe::new("status.message", Role::Text, status).element(&self.frame)),
            )
            .child(
                div()
                    .relative()
                    .flex_none()
                    .pl_3()
                    .text_color(text_muted())
                    .child(format!("{modules} · {theme} theme"))
                    .child(Probe::new("status.modules", Role::Text, modules).element(&self.frame))
                    .child(Probe::new("status.theme", Role::Text, theme).element(&self.frame)),
            )
    }
}

impl Workbench {
    /// The left dock, the documents and the bottom dock, each dock in a
    /// resizable panel of the component library. A hidden dock is left out.
    fn render_docks(
        &mut self,
        layout: DockLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_views =
            |this: &Self, location| !this.platform.contributions().views(location).is_empty();
        let show_left = layout.left.visible && has_views(self, ViewLocation::Left);
        let show_bottom = layout.bottom.visible && has_views(self, ViewLocation::Bottom);
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let height = f32::from(
            self.dock_height
                .unwrap_or_else(|| viewport.height - px(CHROME_HEIGHT)),
        );
        let epoch = self.dock_epoch;

        let center = self.render_center(window, cx).into_any_element();
        let column = if show_bottom {
            let (least, most) = DockLayout::limits(ViewLocation::Bottom, height);
            let bottom = self.dock_panel(ViewLocation::Bottom, window, cx);
            v_resizable(("dock-rows", epoch))
                .on_resize(self.dock_resized(ViewLocation::Bottom, 1, cx))
                .child(
                    // The documents keep what the bottom dock may not take.
                    resizable_panel()
                        .size_range(px((height - most).max(MIN_DOCUMENT_SIZE))..Pixels::MAX)
                        .child(center),
                )
                .child(
                    resizable_panel()
                        .size(px(layout.bottom.size.clamp(least, most)))
                        .size_range(px(least)..px(most))
                        .fixed()
                        .child(bottom),
                )
                .into_any_element()
        } else {
            center
        };
        if !show_left {
            return column;
        }
        let (least, most) = DockLayout::limits(ViewLocation::Left, width);
        let left = self.dock_panel(ViewLocation::Left, window, cx);
        h_resizable(("dock-columns", epoch))
            .on_resize(self.dock_resized(ViewLocation::Left, 0, cx))
            .child(
                resizable_panel()
                    .size(px(layout.left.size.clamp(least, most)))
                    .size_range(px(least)..px(most))
                    .fixed()
                    .child(left),
            )
            .child(
                resizable_panel()
                    .size_range(px((width - most).max(MIN_DOCUMENT_SIZE))..Pixels::MAX)
                    .child(column),
            )
            .into_any_element()
    }

    /// A dock with its views, observed as `dock.<location>` so that its
    /// laid-out size can be read from the semantic snapshot.
    fn dock_panel(
        &mut self,
        location: ViewLocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = location.as_str();
        div()
            .relative()
            .size_full()
            .child(self.render_dock(location, window, cx))
            .child(
                Probe::new(format!("dock.{name}"), Role::Dock, format!("{name} dock"))
                    .element(&self.frame),
            )
            .into_any_element()
    }

    /// What happens when the user lets go of a dock's divider: the dock's
    /// panel (number `panel` of its group) tells the platform its new size.
    fn dock_resized(
        &self,
        location: ViewLocation,
        panel: usize,
        cx: &Context<Self>,
    ) -> impl Fn(&Entity<ResizableState>, &mut Window, &mut App) + 'static {
        let owner = cx.weak_entity();
        move |state, _, cx| {
            let Some(size) = state.read(cx).sizes().get(panel).copied() else {
                return;
            };
            let _ = owner.update(cx, |this, cx| {
                this.activated(&format!("dock.{}.divider", location.as_str()));
                this.platform.set_dock_size(location, f32::from(size));
                this.seen_layout = *this.platform.shell().layout();
                cx.notify();
            });
        }
    }
}

impl Focusable for Workbench {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Workbench {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use_theme(cx);
        // The popup is placed under its title, whose position the previous
        // frame recorded.
        let menu_left = {
            let mut frame = self.frame.borrow_mut();
            let left = self.open_menu.as_ref().and_then(|menu| {
                let id = format!("menu.{menu}");
                frame
                    .nodes
                    .iter()
                    .find(|node| node.id == id)
                    .map(|node| node.bounds.x)
            });
            frame.frame += 1;
            frame.nodes.clear();
            frame.trace_seq = self.platform.shell().trace().last_seq();
            frame.marker = None;
            frame.expected.clear();
            left.unwrap_or(0.)
        };

        let layout = *self.platform.shell().layout();
        if layout != self.seen_layout {
            // A command or a restart changed the layout: panels measured
            // for the old one must start again from the new sizes.
            self.seen_layout = layout;
            self.dock_epoch += 1;
        }
        let docks = self.render_docks(layout, window, cx);
        let dock_height = self.dock_height;
        let workbench = cx.weak_entity();
        let dock_area = div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(docks)
            .child(
                Probe::new("dock.area", Role::Dock, "Dock and document area").element(&self.frame),
            )
            .on_prepaint(move |bounds, window, cx| {
                let height = bounds.size.height;
                if dock_height != Some(height) {
                    // The toolbar can wrap. Rebuild the panel ranges after layout
                    // without treating the reflow as a user resize.
                    let workbench = workbench.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = workbench.update(cx, |this, cx| {
                            if this.dock_height != Some(height) {
                                this.dock_height = Some(height);
                                this.dock_epoch += 1;
                                cx.notify();
                            }
                        });
                    });
                }
            });

        div()
            .id("workbench")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::on_run_command))
            .on_action(cx.listener(Self::on_show_context_menu))
            // Record every pointer press the window receives, before any
            // element handles it and regardless of what is under the pointer,
            // so the trace shows which input led to which command. (Key input
            // is recorded by the keystroke interceptor installed in `new`.)
            .child(
                canvas(|_, _, _| {}, {
                    let this = cx.weak_entity();
                    move |_, _, window, _| {
                        window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture {
                                let _ = this.update(cx, |this, _| {
                                    this.platform.shell_mut().trace_mut().record(
                                        "ui.mouse_down",
                                        format!(
                                            "{:.0},{:.0} button={:?} shift={} control={} alt={} super={}",
                                            f32::from(event.position.x),
                                            f32::from(event.position.y),
                                            event.button,
                                            event.modifiers.shift,
                                            event.modifiers.control,
                                            event.modifiers.alt,
                                            event.modifiers.platform,
                                        ),
                                    );
                                });
                            }
                        });
                    }
                })
                .absolute()
                .size_0(),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && this.open_menu.take().is_some() {
                    if let Some(previous) = this.focus_before_menu.take() {
                        previous.focus(window, cx);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(chrome())
            .text_color(text())
            .text_size(px(FONT_SIZE))
            .child(self.render_menu_bar(cx))
            .child(self.render_toolbar(cx))
            .child(dock_area)
            .child(self.render_status_bar(cx))
            .children(self.render_open_menu(menu_left, self.menu_scope, cx))
            .children(self.render_context_menu())
            .children(self.render_source_choices(cx))
            .when(self.automation_enabled, |element| {
                element.child(crate::semantics::frame_marker(&self.frame))
            })
    }
}
