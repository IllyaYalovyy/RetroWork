//! The toolbar: the buttons and selectors that modules contributed and the
//! buttons that the user put there, drawn in the style View > Toolbar chose.

use std::{collections::HashMap, sync::LazyLock};

use super::*;
use gpui::{AnyView, InteractiveElement, assets::IconName, component::Icon};
use retrowork_platform::{
    MenuContext, ModuleId, ToolbarGroup, ToolbarItem,
    buttons::{ButtonPlace, COMMAND_ADD_BUTTON},
    core::CORE_MODULE_ID,
    profiles,
};
use serde_json::json;

use super::{
    carry::{Carried, CarriedButton},
    menus::MenuOrigin,
};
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

/// The module that buttons belong to which no plugin contributed.
fn core_module() -> ModuleId {
    ModuleId::literal(CORE_MODULE_ID)
}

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
    /// the profile at the right end. A right-click offers the groups and buttons
    /// of one's own.
    pub(super) fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let style = (self.platform.services().get::<ToolbarChoice>())
            .map_or_else(ToolbarStyle::default, |choice| choice.get());
        let mut buttons: Vec<AnyElement> = Vec::new();
        for (group, items) in self.platform.toolbar() {
            let own = group.filter(|group| group.own);
            if items.is_empty() && own.is_none() {
                continue;
            }
            if !buttons.is_empty() {
                let line = div().w(gpui::px(1.)).h(px(18.)).bg(border());
                buttons.push(line.into_any_element());
            }
            match own {
                Some(group) => buttons.push(self.render_own_buttons(&group, items, style, cx)),
                None => buttons.extend(self.render_toolbar_group(&items, style, cx)),
            }
        }
        let toolbar = div()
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
            .child(self.render_profile_selector(style, cx));
        Self::with_toolbar_menu(toolbar, None, cx)
    }

    /// Makes a right-click on `target` open the menu of the toolbar. It acts on
    /// the group or the button that `pointed` names.
    fn with_toolbar_menu<E: InteractiveElement>(
        target: E,
        pointed: Option<Value>,
        cx: &Context<Self>,
    ) -> E {
        target.on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                let origin = pointed.clone().map(MenuOrigin::Buttons);
                this.open_context_menu(MenuContext::Toolbar, event.position, origin, window, cx);
                window.prevent_default();
                cx.stop_propagation();
            }),
        )
    }

    /// A group that the user made. Its buttons can be carried to another place in
    /// it or in another such group. An empty one has a button that adds the first.
    fn render_own_buttons(
        &self,
        group: &ToolbarGroup,
        items: Vec<ToolbarItem>,
        style: ToolbarStyle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let place = |button| ButtonPlace {
            group: group.id.clone(),
            button,
        };
        let pointed = json!({ "group": group.id });
        let mut buttons = Vec::new();
        if items.is_empty() {
            let add = ToolbarItem {
                id: format!("{}.add", group.id),
                title: "Add Button…".to_owned(),
                icon: Some("plus".to_owned()),
                command: CommandId::literal(COMMAND_ADD_BUTTON),
                args: Some(pointed.clone()),
                order: 0,
                group: Some(group.id.clone()),
                owner: core_module(),
            };
            buttons.push(self.render_toolbar_button(&add, style, cx));
        }
        for item in items {
            let place = place(item.order as usize);
            let button = self.render_toolbar_button(&item, style, cx);
            let button = Self::with_toolbar_menu(button, Some(json!(place)), cx);
            let button = Self::takes_buttons(button, place.clone(), cx);
            let (value, kind) = (CarriedButton(place), Carried::Button);
            buttons.push(Self::carried(button, value, kind, &item.title, cx));
        }
        let row = div().flex().flex_none().items_center().gap_1();
        let row = Self::with_toolbar_menu(row.children(buttons), Some(pointed), cx);
        Self::takes_buttons(row, place(usize::MAX), cx).into_any_element()
    }

    /// Whether the choices of a selector or a context menu are open, which a
    /// tooltip of the toolbar would hide.
    fn covers_toolbar(&self) -> bool {
        self.open_selector.is_some() || self.menu.is_some()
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
            owner: core_module(),
        };
        self.render_selector(&item, choices, style, cx)
    }

    /// The buttons of one group. A button keeps the selector after it on its
    /// line, so an action and what it uses wrap together.
    fn render_toolbar_group(
        &self,
        items: &[ToolbarItem],
        style: ToolbarStyle,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut items = (items.iter())
            .map(|item| (item, self.platform.command_choices(&item.command)))
            .peekable();
        let mut groups = Vec::new();
        while let Some((item, choices)) = items.next() {
            let group = div().flex().flex_none().items_center().gap_1();
            let group = match choices {
                Some(choices) => group.child(self.render_selector(item, choices, style, cx)),
                None => {
                    let button = self.render_toolbar_button(item, style, cx);
                    let selector = items
                        .next_if(|(next, choices)| choices.is_some() && next.owner == item.owner)
                        .and_then(|(next, choices)| {
                            Some(self.render_selector(next, choices?, style, cx))
                        });
                    group.child(button).children(selector)
                }
            };
            groups.push(group.into_any_element());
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
    ) -> Stateful<Div> {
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
        let (id, command) = (element_id.clone(), item.command.clone());
        let items = self.choice_items(id, command, choices, Scope::Workbench, cx);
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
            .dropdown_menu(move |menu, _, _| items(menu))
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
}
