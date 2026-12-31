//! The workbench window: menu bar, toolbar, docks, document tabs and status
//! bar, all drawn from what the platform's modules contributed.
//!
//! The view holds no feature logic. Pointer and key input arrives through
//! GPUI's hit testing and key dispatch, is turned into a platform command or a
//! [`ViewEvent`], and the next frame draws whatever the platform then reports.

mod chooser;
mod completion;
mod confirm;
mod dialog_view;
pub(crate) mod edit_preview;
mod find;
mod growth;
mod lines;
mod menus;
mod palette;
mod passing;
mod paths;
mod recovery;
mod render;
pub(crate) mod review;
mod shortcut_dialog;
mod sources;
mod view_input;
mod window_size;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ops::Range,
    rc::Rc,
    time::Duration,
};

use futures::StreamExt as _;
use gpui::{
    Action, AnyElement, AnyWindowHandle, App, AppContext as _, ClickEvent, Context, DispatchPhase,
    Div, ElementId, Entity, EntityId, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    KeyDownEvent, Keystroke, MouseButton, MouseDownEvent, ParentElement as _, Pixels, Render,
    ScrollHandle, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, UniformListScrollHandle, WeakEntity, Window, WindowOptions, canvas,
    component::{
        Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
        tooltip::Tooltip,
    },
    div,
    prelude::FluentBuilder as _,
    uniform_list,
};
use retrowork_platform::{
    AddressCommand, CommandId, DesktopRequest, FocusTarget, Followed, InputModel, KeyChord, MenuId,
    Platform, PropertyModel, Setting, TableModel, TextModel, Tone, TreeModel, ViewAction,
    ViewContent, ViewEvent, ViewId, ViewLocation, ViewTarget,
    core::{COMMAND_EXIT, COMMAND_RESTART},
    own_log::{Watched, complain},
};
use serde_json::Value;

use crate::{
    appearance::{Appearance, Look},
    keymap::{Keymap, Scope},
    palette_choices::PaletteChoices,
    semantics::{Probe, Role, SharedFrame, UiSnapshot},
    theme::{self, *},
};

/// The longest a quit waits for a save of the session that is still running,
/// unless the user asks to quit again.
const QUIT_FLUSH_LIMIT: Duration = Duration::from_secs(600);
const QUIT_WAIT_STATUS: &str = "Finishing shutdown; quit again to exit without waiting";
const QUIT_LAUNCH_STATUS: &str = "Waiting for a program that is just starting, to end it";

/// Key context of the workbench root. Module key bindings are bound in it.
pub const KEY_CONTEXT: &str = "Workbench";

/// GPUI action carrying a platform command. Key bindings contributed by
/// modules dispatch this through GPUI's keymap.
#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = retrowork, no_json)]
pub struct RunCommand {
    /// The command to run.
    pub command: CommandId,
    /// Arguments passed to the command; `None` when it takes none.
    pub args: Option<Value>,
    pub(crate) chord: KeyChord,
    pub(crate) scope: Scope,
}

/// Initialises GPUI Kit and the workbench theme. Call once per application.
pub fn init(cx: &mut App) {
    gpui::init(cx);
    Look::default().apply(None, None, cx);
    menus::bind_keys(cx);
    render::bind_table_keys(cx);
}

/// Opens a window showing `platform`. Dropping the task before it completes
/// cancels the request.
pub fn open_workbench(
    platform: Platform,
    options: WindowOptions,
    cx: &mut App,
) -> Task<gpui::Result<(AnyWindowHandle, Entity<Workbench>)>> {
    let name = (options.titlebar.as_ref()).and_then(|bar| bar.title.clone());
    gpui::open_window(options, cx, |window, cx| {
        cx.new(|cx| {
            let mut workbench = Workbench::new(platform, window, cx);
            workbench.name = name;
            workbench
        })
    })
}

/// Opens a workbench window of the default size in a test.
#[cfg(test)]
fn open_test_workbench(
    platform: Platform,
    cx: &mut gpui::TestAppContext,
) -> (AnyWindowHandle, Entity<Workbench>) {
    let opening = cx.update(|cx| {
        init(cx);
        open_workbench(platform, WindowOptions::default(), cx)
    });
    cx.run_until_parked();
    (futures::FutureExt::now_or_never(opening).expect("the window opened")).unwrap()
}

/// Lets all that waits happen, and draws the window for a test.
#[cfg(test)]
fn draw(cx: &mut gpui::TestAppContext, window: AnyWindowHandle) {
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.simulate_next_frame(cx);
        window.refresh();
        window.draw(cx).clear(cx);
    })
    .unwrap();
}

/// Scroll position of one row of tabs, and the tab last scrolled into view with
/// its position and the width that the row had.
#[derive(Default)]
struct TabStrip {
    scroll: ScrollHandle,
    shown: Option<(usize, String, Pixels)>,
}

/// An input field keeps its draft until the provider changes the revision.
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
    keymap: Rc<Keymap>,
    palette_choices: Rc<PaletteChoices>,
    palette: Option<palette::OpenPalette>,
    chooser: Option<chooser::OpenChooser>,
    shortcut_dialog: Option<shortcut_dialog::ShortcutDialog>,
    focus: FocusHandle,
    /// The name of the application, which the title of the window ends with.
    name: Option<SharedString>,
    /// The title that the window has.
    title: String,
    active_document: Option<retrowork_platform::DocumentId>,
    /// Protects newly requested focus until layout has registered its control.
    focus_requested_frame: Option<u64>,
    path_prompt: Option<Task<()>>,
    name_dialog: Option<Rc<paths::NameDialog>>,
    /// Tells the modules about the caret once it rests.
    caret_rest: Option<Task<()>>,
    /// Tells the platform the size of the window once it rests.
    window_rest: Option<Task<()>>,
    /// A modal dialog owns input until it has finished closing.
    dialog_open: bool,
    /// Whether the open dialog shows a view of a module, other than a list.
    dialog_view: bool,
    /// The recovered changes that the user was offered to save to a new file.
    offered_drafts: BTreeSet<usize>,
    /// The selector on the toolbar whose choices are on the screen.
    open_selector: Option<String>,
    message: render::ShownMessage,
    menu: Option<menus::ShownMenu>,
    /// What had the keyboard before the menu whose command runs now. It gets
    /// the keyboard back, or a dialog that the command opens returns it there.
    return_focus: Option<FocusHandle>,
    /// Whether Alt is held, which shows the letters that open the menus.
    alt_held: bool,
    /// The tree or list whose selected item the menu key acts on while the
    /// editor does not have the keyboard: the one the user pointed at last.
    menu_target: Option<retrowork_platform::MenuContext>,
    filter_input: Entity<InputState>,
    pub(crate) frame: SharedFrame,
    /// Scroll state of each virtualized list, by element id prefix, so that
    /// lists in different views and documents scroll independently.
    lists: HashMap<String, UniformListScrollHandle>,
    /// Scroll position of each property list, by element id prefix, so that it
    /// lasts while the docks change or another tab is in front.
    scrolls: HashMap<String, ScrollHandle>,
    /// What each tree keeps, by element id prefix, for the same time.
    trees: HashMap<String, render::DrawnTree>,
    /// The formatted text of each view, by element id prefix.
    markdown: HashMap<String, render::ShownMarkdown>,
    /// The lines of text of each view, by element id prefix, and the prefix of
    /// those that have the keyboard.
    texts: HashMap<String, render::ShownText>,
    focused_text: Option<String>,
    /// What contains all of a dock that can have the keyboard.
    dock_focus: BTreeMap<ViewLocation, FocusHandle>,
    /// The dock that has the keyboard, or gets it back from an open menu or dialog.
    keyboard_dock: Option<ViewLocation>,
    /// The editor and the place in its text that a click with the middle button
    /// inserts, as long as nothing else was selected.
    offered: Option<(EntityId, Range<usize>)>,
    /// What the user looked for last in a text.
    last_search: Option<find::Search>,
    /// The searches that the bars can bring back, the newest one last.
    past_searches: Vec<find::Search>,
    /// How the selection grew that an editor has now.
    growth: growth::Growth,
    /// The tab rows of the docks and the documents, by name.
    tab_strips: HashMap<String, TabStrip>,
    /// How the user goes through the document tabs, while they do.
    passing: Option<passing::Passing>,
    /// Inputs of docked views, including filters created on first focus.
    view_inputs: BTreeMap<ViewId, Entity<InputState>>,
    submitted_inputs: BTreeMap<ViewId, view_input::ViewInput>,
    forms: render::Forms,
    component_tables: HashMap<String, render::ComponentTable>,
    _subscriptions: Vec<Subscription>,
    _pump: Task<()>,
    shutdown: Option<Task<()>>,
    launch_wait: Option<Task<()>>,
    pub(crate) automation_enabled: bool,
    /// The editor of each open source document that holds its undo history.
    source_editors: HashMap<retrowork_platform::DocumentId, sources::SourceEditor>,
    /// The read-only second view of each source document that both editor
    /// groups show.
    mirrors: HashMap<retrowork_platform::DocumentId, sources::SourceEditor>,
    /// Whether the left button went down in the document area and is still
    /// held. The editors keep their groups until it is released.
    document_pressed: bool,
    /// Whether the user let go of the divider between the editor groups. The
    /// first group's new size is read once it is laid out.
    group_resized: bool,
    /// Last laid-out size of the document area.
    center_size: Option<gpui::Size<Pixels>>,
    /// The document that the user entered by its tab or by a command. The editor
    /// of a source file takes the keyboard from the window when it is next drawn.
    entered: Option<retrowork_platform::DocumentId>,
    /// The title of the tab that the pointer carries, gone once it is let go.
    carried: Option<WeakEntity<render::CarriedTitle>>,
    /// How the list at the caret is scrolled, for its rows and the selected one.
    source_choices_scroll: Option<((u64, Option<usize>), UniformListScrollHandle)>,
    /// The open reviews, one for each editor group that has it as a tab.
    reviews: HashMap<review::ReviewKey, review::ReviewView>,
    native_focus: HashMap<String, FocusHandle>,
    /// The pane whose clicked tab waits for it to take the keyboard.
    entered_pane: Option<crate::views::EnteredPane>,
    /// Whether the last key or click was a key that writes in a source editor.
    types: bool,
    /// Whether what the last input in a tree shows leaves the keyboard there.
    tree_keeps_keyboard: bool,
    edit_preview: Option<edit_preview::EditPreview>,
    /// How the user wants the window to look, once the workbench module has
    /// registered that.
    appearance: Option<Rc<Appearance>>,
    /// The setting for the columns of a review, likewise.
    side_by_side: Option<Rc<Setting<review::sides::SideBySide>>>,
    /// The look the component library was last set to.
    look: Option<Look>,
    /// The latest accent and its subscription live only as long as COSMIC Auto.
    desktop_accent: Option<gpui::Rgba>,
    #[cfg(target_os = "linux")]
    accent_watch: Option<Task<()>>,
    /// The sizes of the shown docks the panels were last built for.
    seen_docks: render::ShownDocks,
    /// The docks beside a divider the user let go of, with their sizes before.
    /// They are laid out with their new sizes next.
    resized_docks: BTreeMap<ViewLocation, f32>,
    /// Last laid-out height of the area shared by the documents and docks.
    dock_height: Option<Pixels>,
    /// Counts layout changes the user did not make with a divider. It is part
    /// of the panel groups' identity, so each such change starts them afresh.
    dock_epoch: u64,
}

impl Workbench {
    /// A workbench for `platform`: binds the modules' key bindings, records
    /// key input in the trace, and runs background completions when the
    /// platform's inbox wakes it.
    pub fn new(platform: Platform, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let keymap = platform.services().get::<Keymap>().unwrap_or_default();
        keymap.reload(&platform, cx);
        sources::configure_languages(&platform, cx);
        let palette_choices = (platform.services().get::<PaletteChoices>()).unwrap_or_default();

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
                    // A failure must not replace the pane in which the user types.
                    this.report_keyboard(window, cx);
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
                let _ = this.update(cx, |this, cx| {
                    this.platform
                        .shell_mut()
                        .trace_mut()
                        .record("ui.key_down", chord_text(&event.keystroke));
                    this.types = this.types_with(&event.keystroke, window, cx);
                    this.menu_key(&event.keystroke);
                    this.source_choice_key(&event.keystroke, window, cx);
                    this.palette_key(&event.keystroke, window, cx);
                    this.chooser_key(&event.keystroke, window, cx);
                    this.shortcut_key(&event.keystroke, window, cx);
                });
            }
        });

        let shutdown = cx.on_app_quit(|this, cx| {
            let shutdown = this.platform.begin_shutdown();
            cx.background_executor().spawn(async move {
                if let Some(shutdown) = shutdown
                    && let Err(error) = shutdown.shutdown(Duration::from_millis(100))
                {
                    complain(format_args!("work was left when it closed: {error}"));
                }
            })
        });
        let owner = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            owner
                .update(cx, |this, cx| {
                    if this.dialog_open {
                        return;
                    }
                    if this.shutdown.is_some() {
                        this.begin_quit(window, cx);
                    } else if this.path_prompt.is_none() {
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
                if this.look.as_ref().is_some_and(Look::follows_desktop) {
                    this.look = None;
                    this.apply_look(window, cx);
                }
            });
        });
        let focus_lost = cx.on_focus_lost(window, Self::return_keyboard);
        let resizes = cx.observe_window_bounds(window, Self::follow_window);
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            this.release_modifiers(window, cx);
            this.platform.window_activated(window.is_window_active());
            this.after_change(window, cx);
        });
        let subscriptions = vec![
            filter_edits,
            keystrokes,
            shutdown,
            appearance,
            focus_lost,
            resizes,
            activation,
        ];

        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let appearance = platform.services().get::<Appearance>();
        let side_by_side = platform.services().get::<Setting<_>>();
        let mut workbench = Self {
            seen_docks: render::ShownDocks::default(),
            resized_docks: BTreeMap::new(),
            active_document: platform
                .shell()
                .active_document()
                .map(|document| document.id),
            platform,
            keymap,
            palette_choices,
            palette: None,
            chooser: None,
            shortcut_dialog: None,
            focus,
            name: None,
            title: String::new(),
            focus_requested_frame: None,
            path_prompt: None,
            name_dialog: None,
            caret_rest: None,
            window_rest: None,
            dialog_open: false,
            dialog_view: false,
            offered_drafts: BTreeSet::new(),
            open_selector: None,
            message: render::ShownMessage::default(),
            menu: None,
            return_focus: None,
            alt_held: false,
            menu_target: None,
            filter_input,
            frame: SharedFrame::default(),
            lists: HashMap::new(),
            scrolls: HashMap::new(),
            trees: HashMap::new(),
            markdown: HashMap::new(),
            texts: HashMap::new(),
            focused_text: None,
            dock_focus: (ViewLocation::DOCKS.into_iter())
                .map(|dock| (dock, cx.focus_handle()))
                .collect(),
            keyboard_dock: None,
            offered: None,
            last_search: None,
            past_searches: Vec::new(),
            growth: growth::Growth::default(),
            tab_strips: HashMap::new(),
            passing: None,
            view_inputs: BTreeMap::new(),
            submitted_inputs: BTreeMap::new(),
            forms: render::Forms::default(),
            component_tables: HashMap::new(),
            _subscriptions: subscriptions,
            _pump: pump,
            shutdown: None,
            launch_wait: None,
            automation_enabled: false,
            source_editors: HashMap::new(),
            mirrors: HashMap::new(),
            document_pressed: false,
            group_resized: false,
            center_size: None,
            entered: None,
            carried: None,
            source_choices_scroll: None,
            reviews: HashMap::new(),
            native_focus: HashMap::new(),
            entered_pane: None,
            types: false,
            tree_keeps_keyboard: false,
            edit_preview: None,
            appearance,
            side_by_side,
            look: None,
            desktop_accent: None,
            #[cfg(target_os = "linux")]
            accent_watch: None,
            dock_height: None,
            dock_epoch: 0,
        };
        workbench.apply_look(window, cx);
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
            if self.can_repeat_quit(command) {
                self.begin_quit(window, cx);
            }
            return;
        }
        let focused = window.focused(cx);
        self.return_focus = self.take_menu();
        self.tree_keeps_keyboard = false;
        // A failure is already reported in Output, status and trace.
        let _ = self.platform.execute(command, args);
        self.after_change(window, cx);
        if let Some(previous) = self.return_focus.take()
            && window.focused(cx) == focused
        {
            previous.focus(window, cx);
        }
    }

    /// A repeated Exit request can still end the wait for shutdown.
    fn can_repeat_quit(&self, command: &CommandId) -> bool {
        self.shutdown.is_some() && !self.dialog_open && command.as_str() == COMMAND_EXIT
    }

    /// Routes view input to its provider and refreshes the window. What the user
    /// typed into a form of the view goes first. Returns whether the provider
    /// accepted the event.
    pub fn view_event(
        &mut self,
        target: &ViewTarget,
        event: ViewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.shutdown.is_some() || !self.send_texts(target, window, cx) {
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
        self.report_keyboard(window, cx);
        if let Some(menu) = self.focused_tree_menu(window)
            && self.tree_menu_key(&menu, action.chord.as_str(), window, cx)
        {
            return;
        }
        if self.keymap.yields_to_available(action, &self.platform) {
            cx.propagate();
            return;
        }
        self.activated(&format!("key.{}", action.chord));
        self.run_or_explain(&action.command, action.args.as_ref(), window, cx);
    }

    /// Runs `command`, or says in the status bar why it cannot run now. What the
    /// user typed in a form reaches its view first. A key
    /// or button is easily used at the wrong moment. That deserves a word about
    /// the reason, but not an error in Output.
    fn run_or_explain(
        &mut self,
        command: &CommandId,
        args: Option<&Value>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.send_all_texts(window, cx);
        // Nothing can run while the application shuts down, but Exit can end
        // the wait for that.
        if self.shutdown.is_none()
            && let Some(reason) = self.platform.command_disabled_reason(command, args)
        {
            self.platform.shell_mut().set_status(reason);
            cx.notify();
            return;
        }
        self.execute(command, args, window, cx);
    }

    /// Records that the user operated a contributed control, one of those
    /// that [`Self::inventory`] lists.
    pub(crate) fn activated(&mut self, control: &str) {
        self.platform
            .shell_mut()
            .trace_mut()
            .record("ui.activate", control);
    }

    /// Ids of every control modules contributed to this window: menu items,
    /// context menu items, toolbar buttons, dock tabs, dock dividers, the
    /// divider between two editor groups and shortcuts (`key.<chord>`),
    /// including the keys that open context menus.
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
        controls.extend(contributions.all_view_actions().map(ViewAction::control));
        let shell = self.platform.shell();
        if shell.editor_groups().split().is_some() {
            controls.push("doc.divider".to_owned());
        }
        for location in ViewLocation::DOCKS {
            let views = shell.docked_views(location);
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
            self.keymap
                .chords()
                .into_iter()
                .map(|chord| format!("key.{chord}")),
        );
        if !contributions.menu_contexts().is_empty() {
            controls.extend(menus::CONTEXT_MENU_KEYS.map(|key| format!("key.{key}")));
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

    /// Stops input and waits off the UI thread for session persistence and
    /// module cleanup. Persistence has its own deadline. A second quit
    /// skips the remaining wait.
    fn begin_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shutdown.is_some() {
            self.exit_now("without waiting", cx);
            return;
        }
        if let Some(reason) = self.platform.shell().close_blocker() {
            self.platform.shell_mut().set_status(reason);
            cx.notify();
            return;
        }
        let shutdown = self.platform.begin_shutdown();
        self.platform.shell_mut().set_status(QUIT_WAIT_STATUS);
        cx.notify();
        // The wait blocks for as long as the disk does, so it has a thread of
        // its own. A failed start also needs to be shown to the user.
        let (finished, wait) = futures::channel::oneshot::channel();
        let _ = std::thread::Builder::new()
            .name("quit-wait".into())
            .spawn(move || {
                let result =
                    shutdown.map_or(Ok(()), |shutdown| shutdown.shutdown(QUIT_FLUSH_LIMIT));
                let _ = finished.send(result);
            });
        self.watch_shutdown(wait, window, cx);
    }

    /// Exits without waiting for what has not finished, and leaves no program
    /// behind. One that is just being started can only be killed after that.
    fn exit_now(&mut self, outcome: &'static str, cx: &mut Context<Self>) {
        if self.platform.kill_programs() {
            self.record_quit(outcome);
            cx.quit();
        } else if self.launch_wait.is_none() {
            self.platform.shell_mut().set_status(QUIT_LAUNCH_STATUS);
            cx.notify();
            let executor = cx.background_executor().clone();
            self.launch_wait = Some(cx.spawn(async move |this, cx| {
                while (this.update(cx, |this, _| !this.platform.kill_programs())).unwrap_or(false) {
                    executor.timer(Duration::from_millis(50)).await;
                }
                let _ = this.update(cx, |this, cx| this.exit_now(outcome, cx));
            }));
        }
    }

    /// Shows a shutdown error if cleanup reports one or the wait thread
    /// drops its sender before reporting a result.
    fn watch_shutdown(
        &mut self,
        wait: futures::channel::oneshot::Receiver<Result<(), String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shutdown = Some(cx.spawn_in(window, async move |this, cx| {
            let result = wait.await.unwrap_or_else(|_| {
                Err("The shutdown worker stopped before reporting its result.".into())
            });
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(()) => {
                    this.record_quit("finished");
                    cx.quit();
                }
                Err(error) => this.show_quit_error(error, window, cx),
            });
        }));
    }

    /// Traces how the wait for shutdown ended.
    fn record_quit(&mut self, outcome: &str) {
        (self.platform.shell_mut().trace_mut()).record("workbench.quit", outcome);
    }

    /// Sets the component library's theme to the look the user chose, when that
    /// changed since it was last set. The library repaints every window.
    fn apply_look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let look = (self.appearance.as_ref()).map_or_else(Look::default, |appearance| {
            appearance.look(
                &self.platform,
                self.look.as_ref(),
                window.appearance().into(),
            )
        });
        if self.look.as_ref() == Some(&look) {
            return;
        }
        #[cfg(target_os = "linux")]
        if !look.cosmic_auto {
            self.accent_watch = None;
            self.desktop_accent = None;
        } else if self.accent_watch.is_none() && !cx.is_test() {
            self.accent_watch = Some(Self::watch_accent(window, cx));
        }
        look.apply(Some(window), self.desktop_accent, cx);
        // The panels of the docks have the sizes of the scale before.
        self.dock_epoch += 1;
        self.look = Some(look);
    }

    /// Receive portal updates off the UI thread. Dropping the window's task
    /// cancels the listener and releases the subscription.
    #[cfg(target_os = "linux")]
    fn watch_accent(window: &Window, cx: &mut Context<Self>) -> Task<()> {
        let (send, mut colors) = futures::channel::mpsc::channel(1);
        let listener = cx
            .background_executor()
            .spawn(crate::appearance::send_accents(send));
        cx.spawn_in(window, async move |this, cx| {
            let _listener = listener;
            while let Some(color) = colors.next().await {
                let alive = this.update_in(cx, |this, window, cx| {
                    if let Some(look) = &this.look
                        && look.cosmic_auto
                        && color != this.desktop_accent
                    {
                        this.desktop_accent = color;
                        look.apply(Some(window), color, cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
    }

    /// Puts the document in front and its project into the title of the window.
    fn name_window(&mut self, window: &mut Window) {
        let shell = self.platform.shell();
        let front = shell.front_document();
        let file = front.and_then(|document| document.backing_file());
        let front = front.map_or("", |document| &document.title);
        // The title of a review has the name of the project already.
        let project = (shell.named_folders().title(file))
            .filter(|project| file.is_some() || !front.contains(project));
        let computer = shell.computer().name.as_deref();
        let parts = [Some(front), project, computer, self.name.as_deref()];
        let parts: Vec<_> = (parts.into_iter().flatten())
            .filter(|part| !part.is_empty())
            .collect();
        let title = parts.join(" — ");
        if self.title != title {
            window.set_window_title(&title);
            self.title = title;
        }
    }

    /// Applies what the platform asked of the front end after any change.
    pub(crate) fn after_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.name_window(window);
        self.apply_look(window, cx);
        self.keymap.reload(&self.platform, cx);
        // The keyboard goes to a document that comes to the front, and to a field of
        // that only then.
        let mut entered = self.platform.shell_mut().take_field_request();
        if let Some((view, field)) =
            entered.take_if(|(view, _)| matches!(view, ViewTarget::View(_)))
        {
            self.enter_form_field(view, field, window, cx);
        }
        self.change_name_dialog(window, cx);
        self.change_chooser_text(window, cx);
        if self.dialog_open {
            // A module can close its dialog at any time, for example when a
            // worker has finished.
            let shown = self.platform.shell().active_view(ViewLocation::Dialog);
            // The message in the status bar tells why a list has nothing to show.
            if shown.is_none() || self.chooser_failed() {
                if self.chooser.is_some() {
                    self.close_chooser(window, cx);
                } else if self.dialog_view {
                    self.close_dialog_view(window, cx);
                }
            }
            cx.notify();
            return;
        }
        self.refresh_source_choices();
        self.follow_modifiers(window.modifiers(), cx);
        if self.platform.shell().quit_requested() {
            // Only the user's own repeated request ends a wait under way.
            if self.shutdown.is_none() {
                self.begin_quit(window, cx);
            }
            return;
        }
        let mut request = self.platform.shell_mut().take_desktop_request();
        if let Some(DesktopRequest::Browse(address)) = &request
            && let Some(command) = self.platform.services().get::<AddressCommand>()
        {
            let address = serde_json::json!({ "address": address });
            // It reports itself when it fails.
            let _ = self.platform.execute(&command.0, Some(&address));
            request = self.platform.shell_mut().take_desktop_request();
        }
        match request {
            Some(DesktopRequest::Open(path)) => {
                let shell = self.platform.shell_mut();
                if let Err(reason) = shell.desktop_has_projects() {
                    shell.report_failure(reason);
                } else if let Ok(url) = url::Url::from_file_path(&path) {
                    cx.open_url(url.as_str());
                    (self.platform.shell_mut().trace_mut())
                        .record("desktop.open-url", url.as_str());
                }
            }
            Some(DesktopRequest::Browse(address) | DesktopRequest::BrowseHere(address)) => {
                cx.open_url(&address);
                (self.platform.shell_mut().trace_mut()).record("desktop.open-url", address);
            }
            Some(DesktopRequest::Copy(text)) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            }
            Some(DesktopRequest::Raise) => window.activate_window(),
            None => {}
        }
        if let Some(command) = self.platform.shell_mut().take_line_command() {
            self.run_line_command(command, window, cx);
        }
        if let Some(command) = self.platform.shell_mut().take_review_command() {
            self.run_review_command(command, window, cx);
        }
        let active = self
            .platform
            .shell()
            .active_document()
            .map(|document| document.id);
        if self.active_document != active {
            self.active_document = active;
            // In a review the keyboard went to the new document already.
            if self.path_prompt.is_none()
                && !self.review_focused(window, cx)
                && self.list_with_keyboard(window, cx).is_none()
            {
                // The previous document's focused control may disappear in the next layout.
                self.focus.focus(window, cx);
            }
        }
        let shell = self.platform.shell();
        self.source_editors
            .retain(|id, _| shell.document(*id).is_some());
        self.mirrors.retain(|id, _| shell.document(*id).is_some());
        self.reviews.retain(|(group, id), _| {
            (shell.editor_groups().group(*group)).is_some_and(|group| group.tabs().contains(id))
        });
        self.sync_filter_input(window, cx);
        if let Some(pane) = self.platform.shell_mut().take_pane_to_enter() {
            // It stays here if nothing in the pane can have it.
            self.focus.focus(window, cx);
            self.enter_pane(&pane, window, cx);
        }
        let focus_request = self.platform.shell_mut().take_focus_request();
        if focus_request.is_some() {
            self.focus_requested_frame = Some(self.frame.borrow().frame);
        }
        match focus_request {
            // The palette is modal: whatever else is pending waits for it
            // to close.
            Some(FocusTarget::CommandPalette) => {
                self.show_palette(None, window, cx);
                cx.notify();
                return;
            }
            Some(FocusTarget::CommandFor(command, args)) => {
                self.show_palette(Some((command, args)), window, cx);
                cx.notify();
                return;
            }
            Some(FocusTarget::ShortcutOf(command, args)) => {
                self.show_shortcut_dialog(&command, args.as_ref(), window, cx);
                return;
            }
            Some(FocusTarget::DocumentFilter) => {
                // What is typed next replaces an old text.
                self.filter_input.update(cx, |input, cx| {
                    input.focus(window, cx);
                    input.select_all(window, cx);
                });
            }
            Some(FocusTarget::DocumentEditor) => {
                let active = (self.platform.shell().active_document()).map(|it| it.id);
                match active.and_then(|id| self.source_editors.get(&id)) {
                    Some(editor) => editor.input.update(cx, |input, cx| input.focus(window, cx)),
                    // It was just opened, and is not drawn yet.
                    None => {
                        self.entered = active;
                        self.focus.focus(window, cx);
                    }
                }
            }
            Some(FocusTarget::Find) => self.open_bar(find::BarMode::Find, window, cx),
            Some(FocusTarget::DocumentReplace) => self.open_bar(find::BarMode::Replace, window, cx),
            Some(FocusTarget::DocumentGoToLine) => {
                self.open_bar(find::BarMode::GoToLine, window, cx)
            }
            Some(FocusTarget::ViewInput(view)) => {
                self.prepare_view_filter(&view, window, cx);
                let content = self.platform.view_content(&view);
                let model = match content.as_ref() {
                    Some(ViewContent::Tree(tree)) => tree.input.as_ref(),
                    Some(ViewContent::InputText(_, model)) => model.as_ref(),
                    Some(ViewContent::InputForm(_, model)) => Some(model),
                    _ => None,
                };
                let field = match model {
                    Some(model) => {
                        let field = self.prepare_view_input(&view, model, window, cx);
                        Some(field.focus_handle(cx))
                    }
                    None => (self.view_inputs.get(&view)).map(|input| input.focus_handle(cx)),
                };
                if let Some(field) = field {
                    field.focus(window, cx);
                }
            }
            Some(FocusTarget::ViewTree(view)) => {
                // Whatever a document behind it does now leaves the keyboard here.
                self.tree_keeps_keyboard = true;
                let tree = self.drawn_tree(&format!("view.{view}"), cx);
                tree.focus.clone().focus(window, cx);
            }
            Some(FocusTarget::ViewText(view)) => self.enter_text(view, window, cx),
            // A menu or a dialog that is not drawn yet looks like lost focus.
            None if self.path_prompt.is_none()
                && self.menu.is_none()
                && !self.dialog_open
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
        if let Some((document, field)) = entered {
            self.enter_form_field(document, field, window, cx);
        }
        // A question takes the keyboard from whatever else got it.
        if let Some(request) = self.platform.shell_mut().take_path_request() {
            self.choose_path(request, window, cx);
        }
        if let Some(confirmation) = self.platform.shell_mut().take_confirmation() {
            self.ask(confirmation, window, cx);
        } else if let Some(offer) = self.platform.take_recovery_offer() {
            self.offer_recovery(offer, window, cx);
        } else if let Some(view) = self.platform.shell().active_view(ViewLocation::Dialog) {
            self.show_dialog_view(view.clone(), window, cx);
        } else if let Some(question) = self.platform.program_question() {
            self.ask_name(question, window, cx);
        } else {
            self.offer_new_refusals(window, cx);
        }
        cx.notify();
    }

    /// Gives the keyboard to the active editor, or else to the workbench, when
    /// what had it is no longer on screen, such as a pane that was hidden.
    fn return_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open || self.path_prompt.is_some() || self.shutdown.is_some() {
            return;
        }
        if let Some(source) = self.next_source() {
            // It stays here for a source without text.
            self.focus.focus(window, cx);
            return self.enter_text(source, window, cx);
        }
        let editor = (self.platform.shell().active_document())
            .and_then(|document| self.source_editors.get(&document.id));
        match editor {
            Some(editor) => (editor.input).update(cx, |input, cx| input.focus(window, cx)),
            None => self.focus.focus(window, cx),
        }
    }

    /// The source that the Output pane shows now in the place of the one whose text had the
    /// keyboard.
    fn next_source(&self) -> Option<ViewId> {
        let shell = self.platform.shell();
        let before = ViewId::new(self.focused_text.as_ref()?.strip_prefix("view.")?).ok()?;
        let pane = shell.pane_of(&before);
        let is_replaced = pane != before && !shell.is_view_shown(before.as_str());
        (is_replaced && shell.is_view_shown(pane.as_str())).then(|| shell.view_in_pane(&pane))
    }

    /// Creates the view's table filter on first focus and synchronizes it
    /// when the provider requests focus again.
    fn prepare_view_filter(&mut self, view: &ViewId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ViewContent::Table(TableModel {
            filter: Some(model),
            ..
        })) = self.platform.view_content(view)
        else {
            return;
        };
        let input = self.view_inputs.entry(view.clone()).or_insert_with(|| {
            let input =
                cx.new(|cx| InputState::new(window, cx).placeholder(model.placeholder.clone()));
            let target = ViewTarget::View(view.clone());
            self._subscriptions.push(cx.subscribe_in(
                &input,
                window,
                move |this, input, event: &InputEvent, window, cx| {
                    let text = input.read(cx).value().to_string();
                    let event = match event {
                        InputEvent::Change => ViewEvent::FilterChanged(text),
                        InputEvent::PressEnter {
                            secondary: false, ..
                        } => ViewEvent::InputSubmitted(text),
                        _ => return,
                    };
                    this.view_event(&target, event, window, cx);
                },
            ));
            input
        });
        if input.read(cx).value().as_ref() != model.text {
            input.update(cx, |input, cx| input.set_value(model.text, window, cx));
        }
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
