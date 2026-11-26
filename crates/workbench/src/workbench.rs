//! The workbench window: menu bar, toolbar, left dock, document tabs, bottom
//! dock and status bar, all drawn from what the platform's modules contributed.
//!
//! The view holds no feature logic. Pointer and key input arrives through
//! GPUI's hit testing and key dispatch, is turned into a platform command or a
//! [`ViewEvent`], and the next frame draws whatever the platform then reports.

mod context_menu;
mod dialog_view;
mod discard;
mod find;
mod lines;
mod paths;
mod recovery;
mod render;
mod sources;

use std::{
    collections::{BTreeMap, HashMap},
    ops::Range,
    rc::Rc,
};

use futures::StreamExt as _;
use gpui::{
    Action, AnyElement, AnyWindowHandle, App, AppContext as _, ClickEvent, Context, DispatchPhase,
    Div, ElementId, Entity, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    KeyBinding, KeyBindingContextPredicate, KeyDownEvent, Keystroke, MouseButton, MouseDownEvent,
    ParentElement as _, Pixels, Render, ScrollHandle, ScrollStrategy, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, UniformListScrollHandle,
    Window, WindowOptions, canvas,
    component::{
        Sizable as _, Theme, ThemeMode,
        input::{Input, InputEvent, InputState},
        tooltip::Tooltip,
    },
    div,
    prelude::FluentBuilder as _,
    px, uniform_list,
};
use retrowork_platform::{
    CommandId, DockLayout, FocusTarget, InputModel, MenuId, Platform, PropertyModel, Setting,
    TableModel, TextLine, TextModel, Tone, TreeModel, ViewContent, ViewEvent, ViewId, ViewLocation,
    ViewTarget,
};
use serde_json::Value;

use crate::{
    semantics::{Probe, Role, SharedFrame, UiSnapshot},
    theme::{self, ThemeChoice, *},
};

/// Key context of the workbench root. Module key bindings are bound in it.
pub const KEY_CONTEXT: &str = "Workbench";

/// Key context of a code editor. Module key bindings are bound in it too, so
/// they win over the editor component's own keys for the same chord: Alt+Shift
/// with an arrow key moves lines instead of selecting words or adding a cursor.
const EDITOR_KEY_CONTEXT: &str = "Input && mode == editor";

/// GPUI action carrying a platform command. Key bindings contributed by
/// modules dispatch this through GPUI's keymap.
#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = retrowork, no_json)]
pub struct RunCommand {
    pub command: CommandId,
    pub args: Option<Value>,
}

/// Initialises GPUI Kit and the workbench theme. Call once per application.
pub fn init(cx: &mut App) {
    gpui::init(cx);
    Theme::change(ThemeMode::Light, None, cx);
    sources::configure_rust(cx);
    context_menu::bind_keys(cx);
}

/// Opens a window showing `platform`.
pub fn open_workbench(
    platform: Platform,
    options: WindowOptions,
    cx: &mut App,
) -> gpui::Result<(AnyWindowHandle, Entity<Workbench>)> {
    gpui::open_window(options, cx, |window, cx| {
        cx.new(|cx| Workbench::new(platform, window, cx))
    })
}

/// Scroll position and what the last frame showed of one virtualized list.
#[derive(Default)]
struct ListState {
    scroll: UniformListScrollHandle,
    seen_len: usize,
    seen_selected: Option<usize>,
}

/// Scroll position of one row of tabs and the tab last scrolled into view.
#[derive(Default)]
struct TabStrip {
    scroll: ScrollHandle,
    shown: Option<String>,
}

/// Creates the input fields of docked and dialog views whose content declares one, and
/// reports Enter in each to its view.
fn create_view_inputs(
    platform: &Platform,
    subscriptions: &mut Vec<Subscription>,
    window: &mut Window,
    cx: &mut Context<Workbench>,
) -> BTreeMap<ViewId, Entity<InputState>> {
    let mut inputs = BTreeMap::new();
    for location in [
        ViewLocation::Left,
        ViewLocation::Bottom,
        ViewLocation::Dialog,
    ] {
        for spec in platform.contributions().views(location) {
            let Some(ViewContent::Tree(TreeModel {
                input: Some(model), ..
            })) = platform.view_content(&spec.id)
            else {
                continue;
            };
            let input = cx.new(|cx| {
                let mut state = InputState::new(window, cx);
                state.set_value(model.initial_text.clone(), window, cx);
                state
            });
            let view = spec.id.clone();
            let clear = model.clear_on_submit;
            subscriptions.push(cx.subscribe_in(
                &input,
                window,
                move |this, input, event: &InputEvent, window, cx| {
                    // A secondary Enter (Ctrl+Enter) belongs to key bindings; it
                    // must not also submit.
                    if matches!(
                        event,
                        InputEvent::PressEnter {
                            secondary: false,
                            ..
                        }
                    ) {
                        let text = input.read(cx).value().to_string();
                        let accepted = this.view_event(
                            &ViewTarget::View(view.clone()),
                            ViewEvent::InputSubmitted(text),
                            window,
                            cx,
                        );
                        if accepted && clear {
                            input.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                    }
                },
            ));
            inputs.insert(spec.id.clone(), input);
        }
    }
    inputs
}

fn eid(id: impl Into<String>) -> ElementId {
    ElementId::Name(SharedString::from(id.into()))
}

/// A keystroke in the notation key bindings use, e.g. `ctrl-shift-s`.
fn chord_text(keystroke: &Keystroke) -> String {
    let modifiers = &keystroke.modifiers;
    let mut text = String::new();
    for (held, name) in [
        (modifiers.control, "ctrl-"),
        (modifiers.alt, "alt-"),
        (modifiers.shift, "shift-"),
        (modifiers.platform, "super-"),
    ] {
        if held {
            text.push_str(name);
        }
    }
    text.push_str(&keystroke.key);
    text
}

/// The workbench window's root view. It draws what the platform's modules
/// contributed and turns pointer and key input into commands and view
/// events; it holds no feature logic of its own.
pub struct Workbench {
    pub(crate) platform: Platform,
    focus: FocusHandle,
    active_document: Option<retrowork_platform::DocumentId>,
    /// Protects newly requested focus until layout has registered its control.
    focus_requested_frame: Option<u64>,
    path_prompt: Option<Task<()>>,
    /// A modal dialog owns input until it has finished closing.
    dialog_open: bool,
    open_menu: Option<MenuId>,
    context_menu: Option<context_menu::ShownContextMenu>,
    /// The tree or list whose selected item the menu key acts on while the
    /// editor does not have the keyboard: the one the user pointed at last.
    menu_target: Option<retrowork_platform::MenuContext>,
    filter_input: Entity<InputState>,
    pub(crate) frame: SharedFrame,
    /// Scroll state of each virtualized list, by element id prefix, so that
    /// lists in different views and documents scroll independently.
    lists: HashMap<String, ListState>,
    /// The left dock, bottom dock and document tab rows, by name.
    tab_strips: HashMap<String, TabStrip>,
    /// Input fields of docked views that declare one, created once.
    view_inputs: BTreeMap<ViewId, Entity<InputState>>,
    _subscriptions: Vec<Subscription>,
    _pump: Task<()>,
    shutdown: Option<Task<()>>,
    pub(crate) automation_enabled: bool,
    source_editors: HashMap<retrowork_platform::DocumentId, sources::SourceEditor>,
    native_focus: HashMap<String, FocusHandle>,
    /// The theme setting, once the workbench module has registered it.
    theme_setting: Option<Rc<Setting<ThemeChoice>>>,
    /// The theme choice the component library was last set to.
    applied_theme: Option<ThemeChoice>,
    /// The dock layout the panels were last built for.
    seen_layout: DockLayout,
    /// Counts layout changes made by commands or a restart. It is part of
    /// the panel groups' identity, so each such change starts them afresh.
    dock_epoch: u64,
}

impl Workbench {
    /// A workbench for `platform`: binds the modules' key bindings, records
    /// key input in the trace, and runs background completions when the
    /// platform's inbox wakes it.
    pub fn new(platform: Platform, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let contexts: Vec<_> = [KEY_CONTEXT, EDITOR_KEY_CONTEXT]
            .into_iter()
            .map(|context| {
                Rc::new(
                    KeyBindingContextPredicate::parse(context)
                        .expect("the key context is a valid name"),
                )
            })
            .collect();
        let mut bindings = Vec::new();
        for binding in platform.contributions().key_bindings() {
            let action = RunCommand {
                command: binding.command.clone(),
                args: binding.args.clone(),
            };
            for context in &contexts {
                match KeyBinding::load(
                    binding.chord.as_str(),
                    Box::new(action.clone()),
                    Some(Rc::clone(context)),
                    false,
                    None,
                    cx,
                ) {
                    Ok(loaded) => bindings.push(loaded),
                    // The platform validated the chord; say so if GPUI disagrees
                    // rather than dropping the shortcut silently.
                    Err(error) => platform.shell().output().append(
                        format!(
                            "Shortcut `{}` of `{}` is not usable: {error}",
                            binding.chord, binding.owner
                        ),
                        Tone::Warning,
                    ),
                }
            }
        }
        cx.bind_keys(bindings);

        let filter_input = cx.new(|cx| InputState::new(window, cx));
        let filter_edits = cx.subscribe_in(
            &filter_input,
            window,
            |this, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = input.read(cx).value().to_string();
                    this.on_filter_edited(text, window, cx);
                } else if matches!(
                    event,
                    InputEvent::PressEnter {
                        secondary: false,
                        ..
                    }
                ) && let Some(document) = this.platform.shell().active_document()
                {
                    this.view_event(
                        &ViewTarget::Document(document.id),
                        ViewEvent::InputSubmitted(input.read(cx).value().to_string()),
                        window,
                        cx,
                    );
                }
            },
        );

        // Background work posts to the platform inbox from other threads; the
        // waker turns each post into a pump on the UI thread.
        let (wake, mut woken) = futures::channel::mpsc::channel::<()>(1);
        let wake = std::sync::Mutex::new(wake);
        platform.set_waker(move || {
            if let Ok(mut wake) = wake.lock() {
                let _ = wake.try_send(());
            }
        });
        let pump = cx.spawn_in(window, async move |this, cx| {
            while woken.next().await.is_some() {
                let alive = this.update_in(cx, |this, window, cx| {
                    if this.shutdown.is_some() {
                        return;
                    }
                    this.platform.pump();
                    this.after_change(window, cx);
                });
                if alive.is_err() {
                    break;
                }
                let (ready, next_frame) = futures::channel::oneshot::channel();
                if this
                    .update_in(cx, |_, window, _| {
                        window.on_next_frame(move |_, _| {
                            let _ = ready.send(());
                        });
                    })
                    .is_err()
                {
                    break;
                }
                if next_frame.await.is_err() {
                    break;
                }
            }
        });

        // Runs before key bindings are resolved, so the trace has the key
        // first and the command it triggered second.
        let own_window = window.window_handle();
        let this = cx.weak_entity();
        let keystrokes = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() == own_window {
                let _ = this.update(cx, |this, _| {
                    this.platform
                        .shell_mut()
                        .trace_mut()
                        .record("ui.key_down", chord_text(&event.keystroke));
                });
            }
        });

        let shutdown = cx.on_app_quit(|this, cx| {
            let persistence = this.platform.begin_shutdown();
            cx.background_executor().spawn(async move {
                if let Some(writer) = persistence
                    && let Err(error) = writer.shutdown(std::time::Duration::from_millis(100))
                {
                    eprintln!("State flush failed: {error}");
                }
            })
        });
        let owner = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            owner
                .update(cx, |this, cx| {
                    if !this.dialog_open && this.path_prompt.is_none() {
                        this.platform.shell_mut().request_quit();
                        this.after_change(window, cx);
                    }
                })
                .is_err()
        });
        let workbench = cx.weak_entity();
        let appearance = window.observe_window_appearance(move |window, cx| {
            let _ = workbench.update(cx, |this, cx| {
                // The desktop matters only to a workbench that follows it.
                if this.applied_theme == Some(ThemeChoice::System) {
                    this.applied_theme = None;
                    this.apply_theme(Some(window), cx);
                }
            });
        });
        let mut subscriptions = vec![filter_edits, keystrokes, shutdown, appearance];
        let view_inputs = create_view_inputs(&platform, &mut subscriptions, window, cx);

        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let workbench_theme_setting = platform.services().get::<Setting<ThemeChoice>>();
        let mut workbench = Self {
            seen_layout: *platform.shell().layout(),
            active_document: platform
                .shell()
                .active_document()
                .map(|document| document.id),
            platform,
            focus,
            focus_requested_frame: None,
            path_prompt: None,
            dialog_open: false,
            open_menu: None,
            context_menu: None,
            menu_target: None,
            filter_input,
            frame: SharedFrame::default(),
            lists: HashMap::new(),
            tab_strips: HashMap::new(),
            view_inputs,
            _subscriptions: subscriptions,
            _pump: pump,
            shutdown: None,
            automation_enabled: false,
            source_editors: HashMap::new(),
            native_focus: HashMap::new(),
            theme_setting: workbench_theme_setting,
            applied_theme: None,
            dock_epoch: 0,
        };
        workbench.apply_theme(Some(window), cx);
        workbench.sync_filter_input(window, cx);
        // Offers recovered changes once the window can show a dialog.
        cx.defer_in(window, |this, window, cx| this.after_change(window, cx));
        workbench
    }

    /// The platform this window shows.
    pub fn platform(&self) -> &Platform {
        &self.platform
    }

    /// The elements drawn in the most recent frame of `window`.
    pub fn snapshot(&self, window: &Window) -> UiSnapshot {
        let frame = self.frame.borrow();
        let size = window.viewport_size();
        UiSnapshot {
            frame: frame.frame,
            width: size.width.into(),
            height: size.height.into(),
            scale: window.scale_factor(),
            window_active: window.is_window_active(),
            trace_seq: frame.trace_seq,
            marker: frame.marker,
            errors: frame
                .expected
                .iter()
                .filter(|id| !frame.nodes.iter().any(|node| &node.id == *id))
                .map(|id| format!("missing observed control `{id}`"))
                .collect(),
            nodes: frame.nodes.clone(),
        }
    }

    fn execute(
        &mut self,
        command: &CommandId,
        args: Option<&Value>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shutdown.is_some() {
            return;
        }
        self.open_menu = None;
        // A failure is already reported in Output, status and trace.
        let _ = self.platform.execute(command, args);
        self.after_change(window, cx);
    }

    /// Routes view input to its provider and refreshes the window. Returns
    /// whether the provider accepted the event.
    pub fn view_event(
        &mut self,
        target: &ViewTarget,
        event: ViewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.shutdown.is_some() {
            return false;
        }
        let accepted = self.platform.view_event(target, event).is_ok();
        self.after_change(window, cx);
        accepted
    }

    fn on_run_command(&mut self, action: &RunCommand, window: &mut Window, cx: &mut Context<Self>) {
        if self.path_prompt.is_some() || self.dialog_open {
            return;
        }
        if self.yields_chord(action) {
            cx.propagate();
            return;
        }
        let shortcut = self
            .platform
            .contributions()
            .chord_for(&action.command, action.args.as_ref())
            .map(|chord| format!("key.{chord}"));
        if let Some(shortcut) = shortcut {
            self.activated(&shortcut);
        }
        self.execute(&action.command, action.args.as_ref(), window, cx);
    }

    /// Whether `action` cannot run now while a command sharing its chord can.
    /// The key press then goes on to that command's binding.
    fn yields_chord(&self, action: &RunCommand) -> bool {
        let args = action.args.as_ref();
        let unavailable = |command: &CommandId, args| {
            self.platform
                .command_disabled_reason(command, args)
                .is_some()
        };
        unavailable(&action.command, args)
            && (self.platform.contributions())
                .shared_bindings(&action.command, args)
                .into_iter()
                .any(|other| !unavailable(&other.command, other.args.as_ref()))
    }

    /// Records that the user operated a contributed control. The UI coverage
    /// gate compares these records with [`Self::inventory`].
    pub(crate) fn activated(&mut self, control: &str) {
        self.platform
            .shell_mut()
            .trace_mut()
            .record("ui.activate", control);
    }

    /// Ids of every control modules contributed to this window: menu items,
    /// context menu items, toolbar buttons, dock tabs, dock dividers and
    /// shortcuts (`key.<chord>`), including the keys that open context menus.
    pub fn inventory(&self) -> Vec<String> {
        let contributions = self.platform.contributions();
        let mut controls = Vec::new();
        for menu in contributions.menus() {
            controls.extend(
                contributions
                    .menu_items(&menu.id)
                    .into_iter()
                    .map(|item| format!("menu.{}.{}", menu.id, item.id)),
            );
        }
        for context in contributions.menu_contexts() {
            let name = context.name();
            controls.extend(
                (contributions.context_menu_items(context).into_iter())
                    .map(|item| format!("context.{name}.{}", item.id)),
            );
        }
        controls.extend(
            contributions
                .toolbar()
                .into_iter()
                .map(|item| format!("toolbar.{}", item.id)),
        );
        for location in [ViewLocation::Left, ViewLocation::Bottom] {
            let views = contributions.views(location);
            if !views.is_empty() {
                controls.push(format!("dock.{}.divider", location.as_str()));
            }
            controls.extend(
                views
                    .into_iter()
                    .map(|view| format!("dock.{}.tab.{}", location.as_str(), view.id)),
            );
        }
        controls.extend(
            contributions
                .key_bindings()
                .iter()
                .map(|binding| format!("key.{}", binding.chord)),
        );
        if !contributions.menu_contexts().is_empty() {
            controls.extend(context_menu::CONTEXT_MENU_KEYS.map(|key| format!("key.{key}")));
        }
        controls
    }

    fn on_filter_edited(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self
            .platform
            .shell()
            .active_document()
            .map(|document| document.id)
        {
            self.view_event(
                &ViewTarget::Document(index),
                ViewEvent::FilterChanged(text),
                window,
                cx,
            );
        }
    }

    /// Stops accepting input and waits up to ten seconds, which a busy disk
    /// may need, for persistence before asking GPUI to quit.
    fn begin_quit(&mut self, cx: &mut Context<Self>) {
        if self.shutdown.is_some() {
            return;
        }
        if let Some(reason) = self.platform.shell().close_blocker() {
            self.platform.shell_mut().set_status(reason);
            cx.notify();
            return;
        }
        let persistence = self.platform.begin_shutdown();
        self.shutdown = Some(cx.spawn(async move |_, cx| {
            cx.background_executor()
                .spawn(async move {
                    if let Some(writer) = persistence
                        && let Err(error) = writer.shutdown(std::time::Duration::from_secs(10))
                    {
                        eprintln!("State flush failed: {error}");
                    }
                })
                .await;
            cx.update(|cx| cx.quit());
        }));
    }

    /// Sets the component library's theme from the theme setting, when the
    /// setting changed since the theme was last set. The library repaints
    /// every window.
    fn apply_theme(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let choice = self
            .theme_setting
            .as_ref()
            .map_or_else(ThemeChoice::default, |setting| setting.get());
        if self.applied_theme == Some(choice) {
            return;
        }
        self.applied_theme = Some(choice);
        choice.apply(window, cx);
    }

    /// Applies what the platform asked of the front end after any change.
    pub(crate) fn after_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_theme(Some(window), cx);
        if self.dialog_open {
            cx.notify();
            return;
        }
        if self.platform.shell().quit_requested() {
            self.begin_quit(cx);
            return;
        }
        if let Some(request) = self.platform.shell_mut().take_path_request() {
            self.choose_path(request, window, cx);
        }
        if let Some(command) = self.platform.shell_mut().take_line_command() {
            self.run_line_command(command, window, cx);
        }
        let active = self
            .platform
            .shell()
            .active_document()
            .map(|document| document.id);
        if self.active_document != active {
            self.active_document = active;
            if self.path_prompt.is_none() {
                // The previous document's focused control may disappear in the next layout.
                self.focus.focus(window, cx);
            }
        }
        self.source_editors
            .retain(|id, _| self.platform.shell().document(*id).is_some());
        self.sync_filter_input(window, cx);
        let focus_request = self.platform.shell_mut().take_focus_request();
        if focus_request.is_some() {
            self.focus_requested_frame = Some(self.frame.borrow().frame);
        }
        match focus_request {
            Some(FocusTarget::DocumentFilter) => {
                self.filter_input
                    .update(cx, |input, cx| input.focus(window, cx));
            }
            Some(FocusTarget::DocumentEditor) => {
                let editor = (self.platform.shell().active_document())
                    .and_then(|document| self.source_editors.get(&document.id));
                if let Some(editor) = editor {
                    editor.input.update(cx, |input, cx| input.focus(window, cx));
                }
            }
            Some(FocusTarget::DocumentFind) => self.open_bar(find::BarMode::Find, window, cx),
            Some(FocusTarget::DocumentReplace) => self.open_bar(find::BarMode::Replace, window, cx),
            Some(FocusTarget::DocumentGoToLine) => {
                self.open_bar(find::BarMode::GoToLine, window, cx)
            }
            Some(FocusTarget::ViewInput(view)) => {
                if let Some(input) = self.view_inputs.get(&view) {
                    input.update(cx, |input, cx| input.focus(window, cx));
                }
            }
            None if self.path_prompt.is_none()
                && self.focus_requested_frame != Some(self.frame.borrow().frame) =>
            {
                self.focus_requested_frame = None;
                // A closed document can leave focus outside the rendered tree.
                if !self.focus.contains_focused(window, cx) {
                    self.focus.focus(window, cx);
                }
            }
            None => {}
        }
        if let Some(request) = self.platform.shell_mut().take_discard_request() {
            self.confirm_discard(request, window, cx);
        } else if let Some(offer) = self.platform.take_recovery_offer() {
            self.offer_recovery(offer, window, cx);
        } else if let Some(view) = self.platform.shell().active_view(ViewLocation::Dialog) {
            self.show_dialog_view(view.clone(), window, cx);
        }
        cx.notify();
    }

    fn active_filter_text(&self) -> Option<String> {
        let index = self
            .platform
            .shell()
            .active_document()
            .map(|document| document.id)?;
        match self.platform.document_content(index)? {
            ViewContent::Table(TableModel {
                filter: Some(filter),
                ..
            }) => Some(filter.text),
            _ => None,
        }
    }

    /// Makes the filter field show the active document's filter, e.g. after
    /// switching tabs or after a command changed the filter.
    fn sync_filter_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.active_filter_text()
            && self.filter_input.read(cx).value().as_ref() != text
        {
            self.filter_input
                .update(cx, |input, cx| input.set_value(text, window, cx));
        }
    }
}
