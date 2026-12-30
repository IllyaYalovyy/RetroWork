//! Draws the Terminal view: the screen of the terminal in front, and tabs above
//! it when there are several.
//!
//! It is apart from the module that runs the terminals, which does not depend
//! on a user interface.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

mod colors;
mod grid;
mod pointer;

use std::{
    cell::{OnceCell, RefCell},
    rc::Rc,
};

use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, CursorStyle, Div, FocusHandle,
    InteractiveElement as _, IntoElement, KeystrokeEvent, MouseButton, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    assets::IconName,
    component::{ActiveTheme as _, Icon, scroll::Scrollbar},
    div,
    prelude::FluentBuilder as _,
};
use retrowork_platform::{ActivationContext, ActivationError, Dependency, Module, ModuleManifest};
use retrowork_terminal::{KeyPress, Meaning, Screen, Tab, Target, TerminalEvent, TerminalModel};
use retrowork_workbench::{
    px,
    semantics::{Control, Role},
    views::{ViewContext, ViewRenderer, ViewRenderers},
};
use semver::Version;

use pointer::{Lines, Pointer};

/// Module id.
pub const MODULE_ID: &str = "retrowork.terminal-view";

/// The height of the tabs.
const TABS: f32 = 24.;

/// Draws the view of the Terminal module.
pub struct TerminalViewModule;

impl Module for TerminalViewModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, "Terminal View", Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_terminal::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(
                retrowork_workbench::views::MODULE_ID,
                "^0.1",
            ))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.require_service::<ViewRenderers>()?
            .register(cx, TerminalRenderer::default())
    }
}

/// The terminal that was drawn last, with what tells whether it has the
/// keyboard.
type Front = Rc<RefCell<Option<(FocusHandle, Screen)>>>;

#[derive(Default)]
struct TerminalRenderer {
    front: Front,
    pointer: Pointer,
    /// Sends keys to [`Self::front`].
    keys: OnceCell<Subscription>,
}

impl ViewRenderer for TerminalRenderer {
    type Model = TerminalModel;

    fn controls(&self) -> &'static [&'static str] {
        &[]
    }

    fn render(
        &self,
        model: &TerminalModel,
        context: &mut ViewContext<'_, TerminalEvent>,
    ) -> AnyElement {
        let (front, guard) = (Rc::clone(&self.front), context.guard());
        self.keys.get_or_init(|| {
            (context.app).intercept_keystrokes(move |event, window, cx| {
                let _ = guard.call(|| pressed(&front, event, window, cx));
            })
        });
        let tabs = (model.tabs.len() > 1).then(|| tabs(&model.tabs, context));
        let body = match (&model.screen, &model.problem) {
            (Some(screen), _) => self.screen(screen, model, context),
            (None, Some(problem)) => failed(problem, context),
            (None, None) => said("Starting a shell…", context),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(tabs)
            .child(body.flex_1().min_h_0())
            .into_any_element()
    }
}

impl TerminalRenderer {
    fn screen(
        &self,
        screen: &Screen,
        model: &TerminalModel,
        context: &mut ViewContext<'_, TerminalEvent>,
    ) -> Div {
        let focus = context.focus_handle("screen");
        let entered = context.take_keyboard();
        if model.wishes.keyboard.take() || entered {
            focus.focus(context.window, context.app);
        }
        if model.wishes.paste.take() {
            let (screen, guard) = (screen.clone(), context.guard());
            (context.window).defer(context.app, move |window, cx| {
                let _ = guard.call(|| paste(&screen, cx));
                window.refresh();
            });
        }
        let has_keyboard = focus.is_focused(context.window);
        screen.set_keyboard(has_keyboard);
        *self.front.borrow_mut() = Some((focus.clone(), screen.clone()));

        let follow = context.component_listener("screen", |target: &Target| {
            Some(TerminalEvent::Open(target.clone()))
        });
        let cells = grid::grid(
            screen.clone(),
            self.pointer.clone(),
            has_keyboard,
            (context.observer(), context.guard()),
            Rc::new(follow),
        );
        let lines = Lines {
            pointer: self.pointer.clone(),
            screen: screen.clone(),
            guard: context.guard(),
        };
        let mut area = div()
            .relative()
            .w_full()
            .pl(px(6.))
            .pt(px(2.))
            .track_focus(&focus)
            .cursor(CursorStyle::IBeam)
            .child(cells);
        for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
            let (pointer, screen, focus) = (self.pointer.clone(), screen.clone(), focus.clone());
            let guard = context.guard();
            area = area.on_mouse_down(button, move |event, window, cx| {
                focus.focus(window, cx);
                // The window would give the keyboard to the workbench.
                window.prevent_default();
                let _ = guard.call(|| pointer.pressed(&screen, event, window, cx));
            });
        }
        let (pointer, screen, guard) = (self.pointer.clone(), screen.clone(), context.guard());
        area.on_scroll(move |event, window, cx| {
            let _ = guard.call(|| pointer.turned(&screen, event, window, cx));
        })
        .child(
            div()
                .absolute()
                .inset_0()
                .child(Scrollbar::vertical(&lines).id("terminal-lines")),
        )
    }
}

/// Gives a key to the terminal that has the keyboard, before the shortcuts of
/// the application get it.
fn pressed(front: &Front, event: &KeystrokeEvent, window: &mut Window, cx: &mut App) {
    let front = front.borrow().clone();
    let Some((_, screen)) = front.filter(|(focus, _)| focus.is_focused(window)) else {
        return;
    };
    let key = &event.keystroke;
    if key.modifiers.platform || screen.has_ended() {
        return;
    }
    let press = KeyPress {
        key: &key.key,
        text: key.key_char.as_deref(),
        ctrl: key.modifiers.control,
        alt: key.modifiers.alt,
        shift: key.modifiers.shift,
    };
    match press.meaning(screen.mode()) {
        None => return,
        Some(Meaning::Input(bytes)) => screen.input(bytes),
        Some(Meaning::Scroll(scroll)) => screen.scroll(scroll),
        Some(Meaning::Copy) => {
            if let Some(text) = screen.selected_text() {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        }
        Some(Meaning::Paste) => paste(&screen, cx),
    }
    window.refresh();
    cx.stop_propagation();
}

fn paste(screen: &Screen, cx: &App) {
    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
        screen.paste(&text);
    }
}

/// A sentence in place of a terminal.
fn said(text: &str, context: &ViewContext<'_, TerminalEvent>) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .gap_2()
        .items_center()
        .justify_center()
        .child(
            div()
                .relative()
                .text_color(context.app.theme().muted_foreground)
                .child(text.to_owned())
                .child(context.observe(Control::new("message", Role::Text, text))),
        )
}

/// Why no shell runs, with a button that starts one again.
fn failed(problem: &str, context: &mut ViewContext<'_, TerminalEvent>) -> Div {
    let retry = context.listener("retry", |_: &ClickEvent| Some(TerminalEvent::New));
    let theme = context.app.theme();
    said(problem, context).child(
        div()
            .id("terminal-retry")
            .relative()
            .px_2()
            .rounded(px(3.))
            .text_color(theme.link)
            .hover(|style| style.bg(theme.list_hover))
            .child("Try Again")
            .on_click(retry)
            .child(context.observe(Control::new("retry", Role::Button, "Try Again"))),
    )
}

/// One tab for each terminal, with a button that closes it.
fn tabs(tabs: &[Tab], context: &mut ViewContext<'_, TerminalEvent>) -> impl IntoElement + use<> {
    let theme = context.app.theme().clone();
    let tabs: Vec<_> = (tabs.iter())
        .map(|tab| {
            let id = tab.id;
            let show = context.component_listener(&format!("tab.{id}"), move |_: &ClickEvent| {
                Some(TerminalEvent::Show(id))
            });
            let close = context
                .component_listener(&format!("tab.{id}.close"), move |_: &ClickEvent| {
                    Some(TerminalEvent::Close(id))
                });
            let label = format!("{} in {}", tab.title, tab.folder);
            let seen = Control::new(format!("tab.{id}"), Role::Tab, &label)
                .value(tab.detail.clone())
                .selected(tab.is_front);
            let close_seen = Control::new(
                format!("tab.{id}.close"),
                Role::Button,
                format!("Close {label}"),
            );
            div()
                .id(("terminal-tab", id))
                .relative()
                .h_full()
                .max_w(px(220.))
                .flex()
                .items_center()
                .gap_1()
                .pl_2()
                .pr_1()
                .border_r_1()
                .border_color(theme.border)
                .when(tab.is_front, |it| it.bg(theme.background))
                .child(div().child(tab.title.clone()))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.muted_foreground)
                        .child(tab.folder.clone()),
                )
                .on_click(show)
                .child(context.observe(seen))
                .child(
                    div()
                        .id(("terminal-tab-close", id))
                        .relative()
                        .p(px(2.))
                        .rounded(px(3.))
                        .hover(|style| style.bg(theme.list_hover))
                        .child(Icon::new(IconName::X).size(px(12.)))
                        .on_click(close)
                        .child(context.observe(close_seen)),
                )
        })
        .collect();
    div()
        .w_full()
        .h(px(TABS))
        .flex_shrink_0()
        .flex()
        .overflow_hidden()
        .bg(theme.tab_bar)
        .border_b_1()
        .border_color(theme.border)
        .children(tabs)
}
