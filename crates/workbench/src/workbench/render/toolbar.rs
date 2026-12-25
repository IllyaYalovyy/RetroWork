//! The toolbar: the buttons and selectors modules contributed, drawn in the
//! style View > Toolbar chose.

use std::{collections::HashMap, sync::LazyLock};

use super::*;
use gpui::{AnyView, assets::IconName, component::Icon};
use retrowork_platform::{MenuContext, ToolbarItem, profiles};

use crate::toolbar::{ToolbarChoice, ToolbarStyle};

/// The widest a selector is drawn; a longer choice is cut short, and its
/// tooltip shows it in full.
const SELECTOR_WIDTH: f32 = 260.;
/// Size of a button that shows only its icon.
const ICON_BUTTON: f32 = 24.;
const ICON_SIZE: f32 = 16.;
/// Font size of the titles below icons.
const CAPTION_SIZE: f32 = 11.;

/// The icons of the component library's catalog by file name, such as `play`.
static ICONS: LazyLock<HashMap<String, IconName>> = LazyLock::new(|| {
    (IconName::ALL.iter())
        .filter_map(|icon| {
            let path = icon.path();
            let name = path.strip_prefix("icons/")?.strip_suffix(".svg")?;
            Some((name.to_owned(), *icon))
        })
        .collect()
});

/// The catalog icon `name` names, if there is one.
pub(in crate::workbench) fn icon_named(name: &str) -> Option<IconName> {
    ICONS.get(name).copied()
}

/// A toolbar tooltip: what the control would do, and why it cannot when it
/// cannot. Registers `id` with the text so that tests can read what is shown.
fn tooltip(
    frame: &SharedFrame,
    id: String,
    text: String,
    reason: Option<String>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + use<> {
    let frame = Rc::clone(frame);
    move |window, cx| {
        let (frame, id, text, reason) = (frame.clone(), id.clone(), text.clone(), reason.clone());
        Tooltip::element(move |_, _| {
            let label = match &reason {
                Some(reason) => format!("{text}\n{reason}"),
                None => text.clone(),
            };
            div()
                .relative()
                .max_w(px(480.))
                .flex()
                .flex_col()
                .child(text.clone())
                .children(
                    reason
                        .clone()
                        .map(|reason| div().text_color(text_muted()).child(reason)),
                )
                .child(Probe::new(id.clone(), Role::Text, label).element(&frame))
        })
        .build(window, cx)
    }
}

impl Workbench {
    /// The groups of buttons that the profile in use shows, and the selector of
    /// the profile at the right end. A right-click offers the groups.
    pub(super) fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let style = (self.platform.services().get::<ToolbarChoice>())
            .map_or_else(ToolbarStyle::default, |choice| choice.get());
        let items = self.platform.contributions().toolbar();
        let shown = (self.platform.shell().shown_buttons()).map(|group| Some(&group.id));
        let mut buttons: Vec<AnyElement> = Vec::new();
        for group in std::iter::once(None).chain(shown) {
            let items: Vec<_> = (items.iter().copied())
                .filter(|item| item.group.as_ref() == group)
                .collect();
            if items.is_empty() {
                continue;
            }
            if !buttons.is_empty() {
                let line = div().w(px(1.)).h(px(18.)).bg(border());
                buttons.push(line.into_any_element());
            }
            buttons.extend(self.render_toolbar_group(items, style, cx));
        }
        div()
            .id("toolbar")
            .min_h(px(TOOLBAR_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .gap_x_3()
            .px_2()
            .py(px(4.))
            .border_b_1()
            .border_color(border())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_3()
                    .gap_y_1()
                    .children(buttons),
            )
            .child(self.render_profile_selector(style, cx))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.open_context_menu(MenuContext::Toolbar, event.position, None, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }),
            )
    }

    /// Whether the choices of a selector or a context menu are open, which a
    /// tooltip of the toolbar would hide.
    fn covers_toolbar(&self) -> bool {
        self.open_selector.is_some() || self.context_menu.is_some()
    }

    /// The selector of the profile, which stays at the right end of the toolbar.
    fn render_profile_selector(&self, style: ToolbarStyle, cx: &mut Context<Self>) -> AnyElement {
        let command = CommandId::literal(profiles::COMMAND_PROFILE);
        let choices = self.platform.command_choices(&command).unwrap_or_default();
        let item = ToolbarItem {
            id: "profile".to_owned(),
            title: "Profile".to_owned(),
            icon: None,
            command,
            args: None,
            order: 0,
            group: None,
            owner: retrowork_platform::ModuleId::literal(retrowork_platform::core::CORE_MODULE_ID),
        };
        self.render_selector(&item, choices, style, cx)
    }

    /// The buttons of one group. A selector keeps the button after it on its
    /// line, so a choice and the action it configures wrap together.
    fn render_toolbar_group(
        &self,
        items: Vec<&ToolbarItem>,
        style: ToolbarStyle,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut items = (items.into_iter())
            .map(|item| (item, self.platform.command_choices(&item.command)))
            .peekable();
        let mut groups = Vec::new();
        while let Some((item, choices)) = items.next() {
            let group = div().flex().flex_none().items_center().gap_1();
            let Some(choices) = choices else {
                let button = group.child(self.render_toolbar_button(item, style, cx));
                groups.push(button.into_any_element());
                continue;
            };
            let selector = self.render_selector(item, choices, style, cx);
            let action = items
                .next_if(|(next, choices)| choices.is_none() && next.owner == item.owner)
                .map(|(next, _)| self.render_toolbar_button(next, style, cx));
            groups.push(group.child(selector).children(action).into_any_element());
        }
        groups
    }

    /// A toolbar button. Its tooltip and its semantic value say what it would
    /// do now, which a command can describe more exactly than its title.
    fn render_toolbar_button(
        &self,
        item: &ToolbarItem,
        style: ToolbarStyle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let element_id = format!("toolbar.{}", item.id);
        let (command, args) = (item.command.clone(), item.args.clone());
        let disabled = self
            .platform
            .command_disabled_reason(&command, args.as_ref());
        let description =
            (self.platform.command_description(&command)).unwrap_or_else(|| item.title.clone());
        let tip = match self.keymap.chord(Scope::Workbench, &command, args.as_ref()) {
            Some(chord) => format!("{description} ({})", chord.display()),
            None => description.clone(),
        };
        let icon = (item.icon.as_deref())
            .and_then(icon_named)
            .filter(|_| style != ToolbarStyle::Text);
        let title = (style != ToolbarStyle::Icons || icon.is_none()).then(|| item.title.clone());
        div()
            .id(eid(element_id.clone()))
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(3.))
            .border_1()
            .border_color(border_light())
            .bg(surface())
            .map(|button| match (style, &title) {
                (ToolbarStyle::TextBelowIcons, _) => {
                    button.flex_col().min_w(px(40.)).px_1p5().py(px(2.))
                }
                (_, None) => button.size(px(ICON_BUTTON)),
                (_, Some(_)) => button.h(px(ICON_BUTTON)).px_2(),
            })
            .hover(|style| style.bg(hover()).border_color(accent()))
            .active(|style| style.bg(chrome_dark()))
            .on_click(cx.listener({
                let control = element_id.clone();
                move |this, _: &ClickEvent, window, cx| {
                    this.activated(&control);
                    this.run_or_explain(&command, args.as_ref(), window, cx);
                }
            }))
            .when(disabled.is_some(), |button| button.opacity(DISABLED))
            .when(!self.covers_toolbar(), |button| {
                button.tooltip(tooltip(
                    &self.frame,
                    format!("{element_id}.tooltip"),
                    tip,
                    disabled.clone(),
                ))
            })
            .children(icon.map(|icon| Icon::new(icon).size(px(ICON_SIZE))))
            .children(title.map(|title| {
                div()
                    .when(style == ToolbarStyle::TextBelowIcons, |title| {
                        title.text_size(px(CAPTION_SIZE))
                    })
                    .child(title)
            }))
            .child(
                Probe::new(element_id, Role::Button, item.title.clone())
                    .value(description)
                    .disabled_reason(disabled)
                    .element(&self.frame),
            )
            .into_any_element()
    }

    /// A toolbar button of a choosing command: it shows the selected choice
    /// and opens the component library's dropdown menu of all of them.
    /// Picking one runs the command with that choice's arguments. A choice
    /// that cannot run is marked with a warning and its reason.
    fn render_selector(
        &self,
        item: &ToolbarItem,
        choices: Vec<Choice>,
        style: ToolbarStyle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let element_id = format!("toolbar.{}", item.id);
        let title = item.title.clone();
        let disabled = self
            .platform
            .command_disabled_reason(&item.command, item.args.as_ref());
        let selected = choices.iter().find(|choice| choice.selected);
        let current = selected.map_or_else(|| title.clone(), |choice| choice.label.clone());
        let unavailable = selected.and_then(|choice| choice.unavailable.clone());
        let items = self.choice_items(element_id.clone(), item.command.clone(), choices, cx);
        let changers = self.changer_items(&element_id, &item.command, cx);
        let button = Button::new(eid(element_id.clone()))
            .xsmall()
            .outline()
            .max_w(px(SELECTOR_WIDTH))
            .when(unavailable.is_some(), |button| {
                button.icon(Icon::new(IconName::TriangleAlert))
            })
            .child(div().min_w_0().truncate().child(current.clone()))
            .dropdown_caret(true)
            .disabled(disabled.is_some())
            .dropdown_menu(move |menu, _, _| changers(items(menu)))
            .on_open_change({
                let (owner, id) = (cx.weak_entity(), element_id.clone());
                move |open, _, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        this.open_selector.take_if(|open| *open == id);
                        if *open {
                            this.open_selector = Some(id.clone());
                        }
                        cx.notify();
                    });
                }
            });
        let control = div()
            .relative()
            .min_w_0()
            .child(button)
            .child(
                Probe::new(element_id.clone(), Role::Button, title.clone())
                    .value(current.clone())
                    .disabled_reason(disabled.clone())
                    .element(&self.frame),
            )
            .children(unavailable.clone().map(|reason| {
                Probe::new(format!("{element_id}.unavailable"), Role::Text, reason)
                    .element(&self.frame)
            }));
        div()
            .id(eid(format!("{element_id}.selector")))
            .relative()
            .min_w_0()
            .flex()
            .items_center()
            .gap_1()
            .map(|selector| match style {
                ToolbarStyle::Icons => selector.child(control),
                ToolbarStyle::TextBelowIcons => selector.flex_col().gap_0().child(control).child(
                    div()
                        .text_size(px(CAPTION_SIZE))
                        .text_color(text_muted())
                        .child(title.clone()),
                ),
                ToolbarStyle::Text => selector
                    .child(div().text_color(text_muted()).child(format!("{title}:")))
                    .child(control),
            })
            .when(!self.covers_toolbar(), |button| {
                button.tooltip(tooltip(
                    &self.frame,
                    format!("{element_id}.tooltip"),
                    format!("{title}: {current}"),
                    disabled.or(unavailable),
                ))
            })
            .into_any_element()
    }

    /// Adds the commands that change what `command` chooses from to the menu of
    /// the selector `control`, after a line.
    fn changer_items(
        &self,
        control: &str,
        command: &CommandId,
        cx: &mut Context<Self>,
    ) -> impl Fn(PopupMenu) -> PopupMenu + use<> {
        let owner = cx.weak_entity();
        let frame = Rc::clone(&self.frame);
        let changers: Vec<_> = (self.platform.choice_changers(command).into_iter())
            .map(|spec| {
                let disabled = self.platform.command_disabled_reason(&spec.id, None);
                (spec.clone(), format!("{control}.{}", spec.id), disabled)
            })
            .collect();
        move |menu| {
            if changers.is_empty() {
                return menu;
            }
            (changers.iter().cloned()).fold(menu.separator(), |menu, (spec, id, disabled)| {
                let (owner, frame) = (owner.clone(), Rc::clone(&frame));
                let (control, title) = (id.clone(), spec.title);
                let enabled = disabled.is_none();
                let row = PopupMenuItem::element(move |_, _| {
                    let probe = Probe::new(id.clone(), Role::MenuItem, title.clone())
                        .disabled_reason(disabled.clone());
                    div()
                        .relative()
                        .child(title.clone())
                        .child(probe.element(&frame))
                });
                menu.item(row.disabled(!enabled).on_click(move |_, window, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        this.activated(&control);
                        this.execute(&spec.id, None, window, cx);
                    });
                }))
            })
        }
    }
}
