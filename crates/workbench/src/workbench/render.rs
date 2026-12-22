//! Workbench layout and chrome.

use std::{collections::HashSet, ffi::OsStr, path::Path};

use super::*;
use gpui::component::{
    ActiveTheme as _, Disableable as _, ElementExt as _, Size,
    button::{Button, ButtonVariants as _},
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    progress::Progress,
    spinner::Spinner,
};
use gpui::{assets::IconName, component::Icon};
use retrowork_platform::{Choice, Severity, StatusAction, StatusLabel, StatusProgress};
mod components;
mod content;
mod docks;
mod tables;
mod toolbar;
pub(super) use components::{ComponentTable, ComponentTree, bind_keys as bind_table_keys};
pub(super) use docks::ShownDocks;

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

/// For each tab, given its title and file, the fewest last folders of its file
/// that no other tab of the same title shares, such as `app/src`. `None` for
/// a tab whose title is unique or that has no file.
fn distinguishing_folders(tabs: &[(&str, Option<&Path>)]) -> Vec<Option<String>> {
    fn folders(path: Option<&Path>) -> Vec<&OsStr> {
        (path.and_then(Path::parent))
            .map(|folder| folder.iter().rev().collect())
            .unwrap_or_default()
    }
    tabs.iter()
        .enumerate()
        .map(|(index, &(title, path))| {
            let own = folders(Some(path?));
            let others: Vec<_> = (tabs.iter().enumerate())
                .filter(|&(other, &(name, _))| other != index && name == title)
                .map(|(_, &(_, path))| folders(path))
                .collect();
            if others.is_empty() {
                return None;
            }
            let depth = (1..=own.len()).find(|&depth| {
                others
                    .iter()
                    .all(|other| other.get(..depth) != Some(&own[..depth]))
            })?;
            let shown: Vec<_> = own[..depth]
                .iter()
                .rev()
                .map(|part| part.to_string_lossy())
                .collect();
            Some(shown.join("/"))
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
            if self.platform.command_choices_in_submenu(&command) {
                rows.push(self.render_submenu(
                    element_id,
                    &item.title,
                    command,
                    choices,
                    disabled.is_some(),
                    cx,
                ));
                continue;
            }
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

    /// Adds the choices of `command` to a menu of the component library. Picking
    /// one records `control` as operated and runs the command with it.
    fn choice_items(
        &self,
        control: String,
        command: CommandId,
        choices: Vec<Choice>,
        cx: &mut Context<Self>,
    ) -> impl Fn(PopupMenu) -> PopupMenu + use<> {
        let owner = cx.weak_entity();
        let frame = Rc::clone(&self.frame);
        move |menu| {
            (choices.iter().zip(choice_ids(&choices))).fold(menu, |menu, (choice, id)| {
                let id = format!("{control}.{id}");
                let label = choice.label.clone();
                let unavailable = choice.unavailable.clone();
                let frame = Rc::clone(&frame);
                let (owner, command, args) = (owner.clone(), command.clone(), choice.args.clone());
                let control = control.clone();
                let selected = choice.selected;
                menu.item(
                    PopupMenuItem::element(move |_, _| {
                        let row = div().flex().items_center().gap_1();
                        let mut probe = Probe::new(id.clone(), Role::MenuItem, label.clone())
                            .selected(selected);
                        let Some(reason) = unavailable.clone() else {
                            return div()
                                .relative()
                                .child(row.child(label.clone()))
                                .child(probe.element(&frame));
                        };
                        probe = probe.value(reason.clone());
                        div()
                            .relative()
                            .flex()
                            .flex_col()
                            .child(
                                row.child(Icon::new(IconName::TriangleAlert).size(px(14.)))
                                    .child(label.clone()),
                            )
                            .child(div().text_xs().text_color(text_muted()).child(reason))
                            .child(probe.element(&frame))
                    })
                    .checked(selected)
                    .on_click(move |_, window, cx| {
                        let _ = owner.update(cx, |this, cx| {
                            this.activated(&control);
                            // A submenu goes away with its menu, too early to
                            // give the keyboard back itself.
                            if let Some(previous) = (this.focus_before_menu.as_ref())
                                .filter(|_| this.open_menu.is_some())
                            {
                                previous.focus(window, cx);
                            }
                            this.execute(&command, Some(&args), window, cx);
                        });
                    }),
                )
            })
        }
    }

    /// The row of an open menu for a choosing command whose choices open beside
    /// it. The submenu scrolls when the window is too low for it.
    fn render_submenu(
        &self,
        element_id: String,
        title: &str,
        command: CommandId,
        choices: Vec<Choice>,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current = (choices.iter().find(|choice| choice.selected))
            .map(|choice| choice.label.clone())
            .unwrap_or_default();
        let items = self.choice_items(element_id.clone(), command, choices, cx);
        let row = Button::new(eid(element_id.clone()))
            .ghost()
            .w_full()
            .h(px(24.))
            .px_3()
            .rounded(px(0.))
            .child(
                div()
                    .w_full()
                    .flex()
                    .justify_between()
                    .text_size(px(FONT_SIZE))
                    .child(title.to_owned())
                    .child("▸"),
            )
            .disabled(disabled)
            .dropdown_menu_with_anchor(gpui::Anchor::LeftCenter, move |menu, window, _| {
                let height = window.viewport_size().height - px(CHROME_HEIGHT);
                items(menu.scrollable(true).max_h(height))
            });
        div()
            .relative()
            .h(px(24.))
            // The backdrop closes the menu on mouse down.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(row)
            .child(
                Probe::new(element_id, Role::MenuItem, title)
                    .value(current)
                    .element(&self.frame),
            )
            .into_any_element()
    }

    /// A tab titled `title`. `detail`, such as the folder that tells two files
    /// of the same name apart, is shown after the title and is the value of its
    /// semantic node.
    fn tab(
        &self,
        element_id: String,
        title: &str,
        detail: Option<String>,
        selected: bool,
    ) -> Stateful<Div> {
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
            .children((detail.clone()).map(|detail| div().text_color(text_muted()).child(detail)))
            .child({
                let probe = Probe::new(element_id, Role::Tab, title).selected(selected);
                match detail {
                    Some(detail) => probe.value(detail),
                    None => probe,
                }
                .element(&self.frame)
            })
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

    fn render_center(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let shell = self.platform.shell();
        let active = shell.active_document().map(|document| document.id);
        let folders = distinguishing_folders(
            &(shell.documents().iter())
                .map(|document| (document.title.as_str(), document.backing_file()))
                .collect::<Vec<_>>(),
        );
        let documents: Vec<(
            retrowork_platform::DocumentId,
            String,
            String,
            Option<String>,
        )> = (shell.documents().iter().zip(folders))
            .map(|(document, folder)| {
                (
                    document.id,
                    format!("doc.tab.{}:{}", document.kind, document.resource),
                    if document.provider.can_close().is_err() {
                        format!("{} *", document.title)
                    } else {
                        document.title.clone()
                    },
                    folder,
                )
            })
            .collect();
        let selected = (documents
            .iter()
            .position(|(index, ..)| Some(*index) == active))
        .map(|position| (position, documents[position].1.as_str()));
        let tabs = self
            .tab_strip("doc", selected)
            .children(
                documents
                    .into_iter()
                    .map(|(index, element_id, title, folder)| {
                        let close_id = format!("{element_id}.close");
                        self.tab(element_id, &title, folder, active == Some(index))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                if this.shutdown.is_some() {
                                    return;
                                }
                                this.platform.activate_document(index);
                                this.clicked_tab = Some(index);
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
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            // Do not let the tab under the button activate.
                                            cx.stop_propagation();
                                            if this.shutdown.is_some() {
                                                return;
                                            }
                                            this.platform.close_document(index);
                                            this.after_change(window, cx);
                                        },
                                    ))
                                    .child("×")
                                    .child(
                                        Probe::new(
                                            close_id,
                                            Role::Button,
                                            format!("Close {title}"),
                                        )
                                        .element(&self.frame),
                                    ),
                            )
                    }),
            );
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
        let titles: Vec<&str> = (self.platform.shell())
            .docked_views(ViewLocation::Left)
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
            .overflow_hidden()
            .text_color(text_muted())
            // Wraps in a narrow dock instead of running into its neighbour.
            .child(
                div()
                    .max_w_full()
                    .px_2()
                    .text_center()
                    .child(text.to_owned()),
            )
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

    /// Keeps each status label whole: labels do not shrink unless one takes
    /// more than 40% of the bar, so a narrow window first hides the
    /// transient message and then the module count.
    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let shell = self.platform.shell();
        let full = shell.status().to_owned();
        let status = compact_paths(&full).into_owned();
        let items = self.platform.contributions().status_entries(shell);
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
                self.render_status_item(id, label, action, cx)
            }))
            .child(
                div()
                    .id("status.message")
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .px_1()
                    .truncate()
                    .tooltip(probed_tooltip(full, "status.message.tooltip", &self.frame))
                    .child(status.clone())
                    .child(Probe::new("status.message", Role::Text, status).element(&self.frame)),
            )
            .child(
                div()
                    .relative()
                    .min_w_0()
                    .pl_3()
                    .truncate()
                    .text_color(text_muted())
                    .child(format!("{modules} · {theme} theme"))
                    .child(Probe::new("status.modules", Role::Text, modules).element(&self.frame))
                    .child(Probe::new("status.theme", Role::Text, theme).element(&self.frame)),
            )
    }

    /// One status label with its severity icon, progress and click action.
    /// Its detail, or its text when it has none, is the tooltip.
    fn render_status_item(
        &self,
        id: String,
        label: StatusLabel,
        action: Option<&StatusAction>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        use gpui::component::Sizable as _;
        let text = label.text;
        let (title, role) = match action {
            Some(StatusAction::Menu(_)) => (format!("{text} ▾"), Role::Menu),
            Some(StatusAction::Command(_)) => (text.clone(), Role::Button),
            None => (text.clone(), Role::Text),
        };
        let tooltip = label.detail.clone().unwrap_or_else(|| text.clone());
        let severity = label
            .severity
            .and_then(|severity| severity_mark(severity, format!("{id}.severity"), &self.frame));
        let progress = label.progress.map(|progress| {
            let shown = match progress {
                StatusProgress::Unknown => {
                    div().child(Spinner::new().with_size(Size::XSmall)).child(
                        Probe::new(format!("{id}.spinner"), Role::Text, "Working")
                            .element(&self.frame),
                    )
                }
                StatusProgress::Known(done) => {
                    let percent = (done.clamp(0., 1.) * 100.).round();
                    div()
                        .w(px(48.))
                        .child(
                            Progress::new(eid(format!("{id}.progress")))
                                .value(percent)
                                .with_size(Size::XSmall),
                        )
                        .child(
                            Probe::new(format!("{id}.progress"), Role::Text, format!("{percent}%"))
                                .element(&self.frame),
                        )
                }
            };
            shown.relative().flex_none()
        });
        let probe = Probe::new(id.clone(), role, text);
        div()
            .id(eid(id.clone()))
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .max_w(gpui::relative(0.4))
            .px_1()
            .tooltip(probed_tooltip(
                tooltip,
                format!("{id}.tooltip"),
                &self.frame,
            ))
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
                        item.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.activated(&control);
                            this.execute(&command, None, window, cx);
                        }))
                    }
                }
            })
            .children(severity)
            .children(progress)
            .child(div().min_w_0().truncate().child(title))
            .child(probe.element(&self.frame))
    }
}

/// Room left beside a tooltip for its padding and border.
const TOOLTIP_MARGIN: f32 = 32.;

/// A tooltip that shows `text`, wrapped, and records it as element `id`
/// while it is drawn, so tests see it only when a user would.
pub(super) fn probed_tooltip(
    text: String,
    id: impl Into<String>,
    frame: &SharedFrame,
) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let id = id.into();
    let frame = Rc::clone(frame);
    move |window, cx| {
        let (text, id, frame) = (text.clone(), id.clone(), frame.clone());
        Tooltip::element(move |window, _| {
            // GPUI moves a tooltip back into the window but does not narrow
            // it, so a wide one would be cut off in a narrow window.
            let fits = window.viewport_size().width - px(TOOLTIP_MARGIN);
            div()
                .relative()
                .max_w(px(960.).min(fits))
                .whitespace_normal()
                .child(text.clone())
                .child(Probe::new(id.clone(), Role::Text, text.clone()).element(&frame))
        })
        .build(window, cx)
    }
}

/// `text` with each absolute path of two or more parts shortened to its
/// last part, such as `/home/me/app/src/main.rs:5:9` to `main.rs:5:9`, so
/// directories do not crowd out what a status line says. Callers show the
/// whole text on hover.
pub(super) fn compact_paths(text: &str) -> std::borrow::Cow<'_, str> {
    let mut shown = String::new();
    let mut changed = false;
    for word in text.split_inclusive(char::is_whitespace) {
        let body = word.trim_end_matches(char::is_whitespace);
        let rest = body.trim_start_matches(['(', '[', '`', '\'', '"']);
        let lead = &body[..body.len() - rest.len()];
        let parts = rest
            .strip_prefix('/')
            .map(|path| path.trim_end_matches('/'));
        match parts.and_then(|path| path.rsplit_once('/')) {
            Some((_, last)) if !last.is_empty() => {
                shown.push_str(lead);
                shown.push_str(last);
                shown.push_str(&word[body.len()..]);
                changed = true;
            }
            _ => shown.push_str(word),
        }
    }
    if changed { shown.into() } else { text.into() }
}

/// An icon whose shape tells an error from a warning, so the two differ
/// without color. Its probe `id` is labelled with the severity. Notes have
/// no mark.
pub(super) fn severity_mark(severity: Severity, id: String, frame: &SharedFrame) -> Option<Div> {
    let icon = match severity {
        Severity::Error => IconName::CircleX,
        Severity::Warning => IconName::TriangleAlert,
        Severity::Note => return None,
    };
    Some(
        div()
            .relative()
            .flex_none()
            .child(Icon::new(icon).size(px(14.)))
            .child(Probe::new(id, Role::Text, severity.label()).element(frame)),
    )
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

        let shown = self.shown_docks();
        if shown != self.seen_docks {
            // A command or a restart changed which docks are shown or their
            // sizes: panels measured for the old ones must start again.
            self.seen_docks = shown;
            self.dock_epoch += 1;
        }
        let docks = self.render_docks(window, cx);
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
                                            "{:.0},{:.0}",
                                            f32::from(event.position.x),
                                            f32::from(event.position.y)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_of_the_same_name_show_the_folders_that_differ() {
        let alpha = Path::new("/work/alpha/src/main.rs");
        let beta = Path::new("/work/beta/src/main.rs");
        let tool = Path::new("/work/alpha/src/bin/main.rs");
        let tabs = [
            ("main.rs", Some(alpha)),
            ("lib.rs", Some(Path::new("/work/alpha/src/lib.rs"))),
            ("main.rs", Some(beta)),
            ("main.rs", Some(tool)),
            ("Settings", None),
        ];
        assert_eq!(
            distinguishing_folders(&tabs),
            [
                Some("alpha/src".to_owned()),
                None,
                Some("beta/src".to_owned()),
                Some("bin".to_owned()),
                None,
            ]
        );
    }

    #[test]
    fn absolute_paths_are_shortened_to_their_last_part() {
        assert_eq!(
            compact_paths("Source: /home/me/app/src/main.rs:5:9"),
            "Source: main.rs:5:9"
        );
        assert_eq!(
            compact_paths("Cannot save as /home/me/app/main.rs: it is open in another document"),
            "Cannot save as main.rs: it is open in another document"
        );
        assert_eq!(
            compact_paths("Opening project /home/me/checkouts/verify-alpha…"),
            "Opening project verify-alpha…"
        );
        assert_eq!(compact_paths("Renamed (`/a/b/c.rs`)"), "Renamed (`c.rs`)");
        for unchanged in [
            "Building 3/10",
            "src/lib.rs:3:5",
            "/tmp",
            "https://x/y",
            "a / b",
        ] {
            assert_eq!(compact_paths(unchanged), unchanged);
        }
    }
}
