//! Typed native renderers with view-scoped events and observable controls.

use crate::{
    Workbench,
    palette_choices::PaletteChoices,
    semantics::{Control, SharedFrame},
    theme::{FONT_SIZE, px},
    toolbar::ToolbarChoice,
};
use gpui::{
    AnyElement, App, ClickEvent, Context, FocusHandle, Hsla, ImageSource, IntoElement, MouseButton,
    StyleRefinement, Styled, WeakEntity, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Icon,
        text::{TextView, TextViewStyle},
    },
    rems,
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, Module, ModuleFailure, ModuleGuard,
    ModuleId, ModuleManifest, NameKind, NativeModel, NativeValue, Registry, RowKind, RunState,
    SessionState, Severity, Tone, ViewEvent, ViewTarget,
};
use serde_json::{Value, json};
use std::{collections::HashMap, marker::PhantomData, rc::Rc};

pub use crate::workbench::edit_preview::workspace_diff;

/// Draws a row's kind using the bundled icon catalog, in the label's text
/// color unless the kind has its own.
pub fn row_icon(kind: RowKind) -> Icon {
    let name = match kind {
        RowKind::Problem(severity) => {
            let name = match severity {
                Severity::Error => IconName::CircleX,
                Severity::Warning => IconName::TriangleAlert,
                Severity::Note => IconName::Info,
            };
            return Icon::new(name)
                .size(px(14.))
                .text_color(crate::theme::tone(severity.tone()));
        }
        RowKind::Run(state) => {
            let (name, tone) = match state {
                RunState::Running => (IconName::CircleDashed, Tone::Info),
                RunState::Passed => (IconName::CircleCheck, Tone::Success),
                RunState::Failed => (IconName::CircleX, Tone::Error),
                RunState::Ignored => (IconName::CircleSlash, Tone::Muted),
                RunState::Unfinished => (IconName::CircleQuestionMark, Tone::Warning),
            };
            return Icon::new(name)
                .size(px(14.))
                .text_color(crate::theme::tone(tone));
        }
        RowKind::Project { .. } => IconName::Briefcase,
        RowKind::Package => IconName::Package,
        RowKind::Target => IconName::Target,
        RowKind::Module => IconName::Blocks,
        RowKind::TestModule => IconName::FlaskConical,
        RowKind::Folder => IconName::Folder,
        RowKind::GeneratedSource => IconName::Sparkles,
        RowKind::File => IconName::FileText,
        RowKind::Computer => IconName::Server,
        RowKind::Repository | RowKind::Branch { remote: false } => IconName::GitBranch,
        RowKind::Branch { remote: true } => IconName::Cloud,
        RowKind::Commit => IconName::GitCommitHorizontal,
        RowKind::Review => IconName::GitCompare,
        RowKind::Merge => IconName::GitMerge,
        RowKind::Match => IconName::Search,
        RowKind::Name(kind) => name_icon(kind),
        RowKind::Message => IconName::Info,
        RowKind::Retry => IconName::RefreshCw,
        _ => IconName::File,
    };
    Icon::new(name).size(px(14.))
}

/// The icon of a name in a program.
fn name_icon(kind: NameKind) -> IconName {
    match kind {
        NameKind::Module => IconName::Braces,
        NameKind::Struct => IconName::Box,
        NameKind::Enum => IconName::Layers2,
        NameKind::Variant => IconName::CircleDot,
        NameKind::Trait => IconName::Puzzle,
        NameKind::Type => IconName::Type,
        NameKind::Implementation => IconName::Component,
        NameKind::Constant => IconName::SquarePi,
        NameKind::Function => IconName::SquareFunction,
        NameKind::Method => IconName::SquareM,
        NameKind::Macro => IconName::SquareExclamationPoint,
        NameKind::Field => IconName::Tag,
        NameKind::Variable => IconName::Variable,
        NameKind::Keyword => IconName::KeyRound,
        NameKind::Snippet => IconName::SquareDashedBottomCode,
        NameKind::Other => IconName::Square,
    }
}

/// The colour that names of `kind` have in source code.
pub(crate) fn name_color(kind: NameKind, cx: &App) -> Option<Hsla> {
    let name = match kind {
        NameKind::Module | NameKind::Implementation | NameKind::Snippet | NameKind::Other => {
            return None;
        }
        NameKind::Struct | NameKind::Enum | NameKind::Trait | NameKind::Type => "type",
        NameKind::Constant | NameKind::Variant => "constant",
        NameKind::Function | NameKind::Method | NameKind::Macro => "function",
        NameKind::Field => "property",
        NameKind::Variable => "variable",
        NameKind::Keyword => "keyword",
    };
    cx.theme().highlight_theme.style(name)?.color
}

/// Gives formatted text the look of the views and lets the user select in it.
///
/// Such text comes from tools, libraries and other people, so it loads no
/// images. `follow` gets the address of each link that the user follows.
pub fn formatted(
    text: TextView,
    follow: impl Fn(String, &mut Window, &mut App) + Send + Sync + 'static,
    cx: &App,
) -> TextView {
    let style = TextViewStyle::default()
        .paragraph_gap(rems(0.5))
        .heading_font_size(|level, _| match level {
            1 => px(FONT_SIZE + 2.),
            2 => px(FONT_SIZE + 1.),
            _ => px(FONT_SIZE),
        })
        .code_block(
            StyleRefinement::default()
                .bg(cx.theme().muted)
                .px_2()
                .py_1()
                .border_0()
                .text_size(px(FONT_SIZE - 0.5)),
        );
    text.style(style)
        .selectable(true)
        .image_source(|_| ImageSource::from(|_: &mut Window, _: &mut App| None))
        // A block of code is shown without a bar of controls above it.
        .code_block_actions(|_, _, _| gpui::Empty)
        .on_link_click(move |address, event, window, cx| {
            let pressed = match event {
                ClickEvent::Mouse(click) => click.up.button != MouseButton::Right,
                _ => true,
            };
            if pressed {
                follow(address.to_string(), window, cx);
            }
        })
}

/// Module that owns the native renderer registry.
pub const MODULE_ID: &str = "retrowork.workbench";

/// A pane whose tab the user clicked and that takes the keyboard when it next
/// draws what can have it.
pub(crate) struct EnteredPane {
    prefix: String,
    /// What had the keyboard after the click. If something else has it by
    /// then, the user went elsewhere.
    focused: Option<FocusHandle>,
}

impl EnteredPane {
    /// The pane drawn with `prefix`, clicked just now.
    pub(crate) fn new(prefix: String, window: &Window, cx: &App) -> Self {
        Self {
            prefix,
            focused: window.focused(cx),
        }
    }

    /// Whether the pane drawn with `prefix` is the one that is `waiting` and
    /// takes the keyboard now. It is asked only once.
    pub(crate) fn take(
        waiting: &mut Option<Self>,
        prefix: &str,
        window: &Window,
        cx: &App,
    ) -> bool {
        (waiting.take_if(|pane| pane.prefix == prefix))
            .is_some_and(|pane| pane.focused == window.focused(cx))
    }
}

/// An event destination bound to one provider and one observed control.
pub struct EventSink<E> {
    guard: ModuleGuard,
    owner: WeakEntity<Workbench>,
    target: ViewTarget,
    control: String,
    focus: Option<FocusHandle>,
    event: PhantomData<E>,
}
impl<E: Clone + std::fmt::Debug + PartialEq + 'static> EventSink<E> {
    /// Sends an event through its owning provider. Returns false after the window is gone.
    pub fn send(&self, event: E, window: &mut Window, cx: &mut App) -> bool {
        if let Some(focus) = &self.focus {
            focus.focus(window, cx);
        }
        self.owner
            .update(cx, |workbench, cx| {
                workbench.activated(&self.control);
                workbench.view_event(
                    &self.target,
                    ViewEvent::Native(NativeValue::new(event)),
                    window,
                    cx,
                );
            })
            .is_ok()
    }

    /// Sends what `event` gives, if anything. That is code of the view, so a panic in it
    /// only turns off the module of the view.
    pub fn send_from(
        &self,
        window: &mut Window,
        cx: &mut App,
        event: impl FnOnce(&App) -> Option<E>,
    ) {
        if let Ok(Some(event)) = self.guard.call(|| event(cx)) {
            cx.stop_propagation();
            self.send(event, window, cx);
        }
    }
}

/// Native rendering access without exposing the concrete workbench context.
pub struct ViewContext<'a, E> {
    /// The window the view is drawn in.
    pub window: &'a mut Window,
    /// The application context.
    pub app: &'a mut App,
    raw: ScopedView,
    focus: &'a mut HashMap<String, FocusHandle>,
    entered: &'a mut Option<EnteredPane>,
    event: PhantomData<E>,
}

/// The private destination and semantic namespace of one rendered view.
struct ScopedView {
    prefix: String,
    target: ViewTarget,
    owner: WeakEntity<Workbench>,
    frame: SharedFrame,
    guard: ModuleGuard,
}
/// Records controls of one view from callbacks that run after
/// [`ViewRenderer::render`] returns, such as the item renderers a component
/// library calls while it lays out.
#[derive(Clone)]
pub struct Observer {
    prefix: String,
    frame: SharedFrame,
}
impl Observer {
    /// Observes actual bounds and the control's state during layout.
    pub fn observe(&self, mut control: Control) -> impl IntoElement + use<> {
        control.id = format!("{}.{}", self.prefix, control.id);
        control.element(&self.frame)
    }
}

impl<E: Clone + std::fmt::Debug + PartialEq + 'static> ViewContext<'_, E> {
    /// Observes actual bounds and the declared control's state during layout.
    pub fn observe(&self, control: Control) -> impl IntoElement + use<E> {
        self.observer().observe(control)
    }
    /// An observer for controls drawn by callbacks that outlive this call.
    pub fn observer(&self) -> Observer {
        Observer {
            prefix: self.raw.prefix.clone(),
            frame: self.raw.frame.clone(),
        }
    }
    /// Calls code of the module that draws this view. GPUI calls what it is handed after
    /// [`ViewRenderer::render`] has returned, and a panic there ends the application. So
    /// all code of the view in such a function goes through this. It has to be inside of
    /// the function, because GPUI cannot draw on if a panic goes through it.
    pub fn guard(&self) -> ModuleGuard {
        self.raw.guard.clone()
    }
    /// Whether the user clicked the tab of this view to work in it, so what takes
    /// its keys should take the keyboard. True once: ask only when the view has
    /// drawn that.
    pub fn take_keyboard(&mut self) -> bool {
        EnteredPane::take(self.entered, &self.raw.prefix, self.window, self.app)
    }
    /// Retains keyboard focus identity across frames of this view.
    pub fn focus_handle(&mut self, id: &str) -> FocusHandle {
        self.focus
            .entry(format!("{}.{}", self.raw.prefix, id))
            .or_insert_with(|| self.app.focus_handle())
            .clone()
    }
    /// Creates a callback whose emitted events can reach only this view's provider.
    pub fn listener<I: 'static, F: Fn(&I) -> Option<E> + 'static>(
        &mut self,
        id: &str,
        map: F,
    ) -> impl Fn(&I, &mut Window, &mut App) + use<E, I, F> {
        let focus = self.focus_handle(id);
        let sink = self.bind_sink(id, Some(focus));
        move |input, window, cx| sink.send_from(window, cx, |_| map(input))
    }

    /// Creates a callback for a component that already manages its own focus.
    pub fn component_listener<I: 'static, F: Fn(&I) -> Option<E> + 'static>(
        &self,
        id: &str,
        map: F,
    ) -> impl Fn(&I, &mut Window, &mut App) + use<E, I, F> {
        let sink = self.sink(id);
        move |input, window, cx| sink.send_from(window, cx, |_| map(input))
    }

    /// Where callbacks that need more than their input send events of the control `id`.
    pub fn sink(&self, id: &str) -> EventSink<E> {
        self.bind_sink(id, None)
    }

    fn bind_sink(&self, id: &str, focus: Option<FocusHandle>) -> EventSink<E> {
        EventSink {
            guard: self.guard(),
            owner: self.raw.owner.clone(),
            target: self.raw.target.clone(),
            control: format!("{}.{}", self.raw.prefix, id),
            focus,
            event: PhantomData,
        }
    }
}

/// A renderer accepts only its declared model and emits only that model's event type.
pub trait ViewRenderer: 'static {
    /// State accepted by this renderer and the events its controls may emit.
    type Model: NativeModel;
    /// Controls that must be observable whenever this view is drawn.
    fn controls(&self) -> &'static [&'static str];
    /// Draws native GPUI elements without changing the model or performing I/O.
    /// Functions that it hands to GPUI call their code through [`ViewContext::guard`].
    fn render(
        &self,
        model: &Self::Model,
        context: &mut ViewContext<'_, <Self::Model as NativeModel>::Event>,
    ) -> AnyElement;
}

/// The keyboard focus that views keep across frames, and the pane that waits
/// for it.
type Keyboard<'a> = (
    &'a mut HashMap<String, FocusHandle>,
    &'a mut Option<EnteredPane>,
);

/// Erases a renderer only after its model/event relationship has been checked by Rust.
trait ErasedRenderer {
    fn model_type(&self) -> std::any::TypeId;
    fn render(
        &self,
        model: &NativeValue,
        raw: ScopedView,
        keyboard: Keyboard<'_>,
        window: &mut Window,
        app: &mut App,
    ) -> AnyElement;
}
impl<T: ViewRenderer> ErasedRenderer for T {
    fn model_type(&self) -> std::any::TypeId {
        std::any::TypeId::of::<T::Model>()
    }
    fn render(
        &self,
        model: &NativeValue,
        raw: ScopedView,
        (focus, entered): Keyboard<'_>,
        window: &mut Window,
        app: &mut App,
    ) -> AnyElement {
        let expected = (self.controls().iter()).map(|id| format!("{}.{id}", raw.prefix));
        let (frame, expected) = (Rc::clone(&raw.frame), expected.collect::<Vec<_>>());
        let model = model
            .get::<T::Model>()
            .expect("registered model type matches its renderer");
        let drawn = ViewRenderer::render(
            self,
            model,
            &mut ViewContext {
                window,
                app,
                raw,
                focus,
                entered,
                event: PhantomData,
            },
        );
        // Not before, as nothing is drawn after a panic.
        frame.borrow_mut().expected.extend(expected);
        drawn
    }
}

/// Registry of native renderers owned by their contributing modules.
pub struct ViewRenderers {
    renderers: Registry<Rc<dyn ErasedRenderer>>,
}
impl Default for ViewRenderers {
    fn default() -> Self {
        Self {
            renderers: Registry::new(ModuleId::literal(MODULE_ID)),
        }
    }
}
impl ViewRenderers {
    /// Stages a typed renderer and removes it when its module shuts down.
    pub fn register<T: ViewRenderer>(
        &self,
        cx: &mut ActivationContext<'_>,
        renderer: T,
    ) -> Result<(), ActivationError> {
        let controls = renderer.controls();
        let mut unique = std::collections::BTreeSet::new();
        for id in controls {
            if id.is_empty() || !unique.insert(id) {
                return Err(ActivationError::new(
                    "native controls must have unique nonempty IDs",
                ));
            }
        }
        self.renderers
            .register(cx, std::any::type_name::<T::Model>(), Rc::new(renderer))
    }

    /// Draws `model`, unless no renderer takes it or the module of the renderer has failed.
    pub(crate) fn render(
        &self,
        model: &NativeValue,
        destination: (String, ViewTarget),
        frame: SharedFrame,
        keyboard: Keyboard<'_>,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) -> Option<Result<AnyElement, ModuleFailure>> {
        let renderer = self.renderers.get(model.type_name())?;
        let (prefix, target) = destination;
        let raw = ScopedView {
            prefix,
            target,
            owner: cx.weak_entity(),
            frame,
            guard: renderer.guard().clone(),
        };
        let draw = |renderer: &Rc<dyn ErasedRenderer>| {
            (renderer.model_type() == model.concrete_type())
                .then(|| renderer.render(model, raw, keyboard, window, cx))
        };
        renderer.call(draw).transpose()
    }
}

/// Keeps the look of the toolbar and the choices of the command palette with
/// the session.
struct WorkbenchSession {
    toolbar: Rc<ToolbarChoice>,
    palette: Rc<PaletteChoices>,
}

impl SessionState for WorkbenchSession {
    fn save(&self) -> Value {
        json!({ "style": self.toolbar.save(), "palette": self.palette.save() })
    }

    /// Takes over what was saved even when documents are not reopened, because
    /// it is a preference rather than part of the work.
    fn restore(&self, saved: &Value, _reopen: bool, _cx: &mut CommandContext<'_>) {
        self.toolbar.restore(&saved["style"]);
        self.palette.restore(&saved["palette"]);
    }
}

/// Provides native rendering before UI plugins activate, the Settings and
/// Keyboard Shortcuts documents, the look of the window, and the user's choices
/// about the toolbar and the command palette.
pub struct WorkbenchModule;
impl Module for WorkbenchModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, "Workbench", semver::Version::new(0, 1, 0))
    }
    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let renderers = Rc::new(ViewRenderers::default());
        crate::settings_view::contribute(cx)?;
        crate::shortcuts_view::contribute(cx, &renderers)?;
        crate::appearance::contribute(cx)?;
        crate::workbench::review::sides::contribute(cx)?;
        let toolbar = crate::toolbar::contribute(cx)?;
        let palette = Rc::new(PaletteChoices::register(cx)?);
        cx.provide(Rc::clone(&palette))?;
        cx.session_state(Rc::new(WorkbenchSession { toolbar, palette }))?;
        cx.provide(renderers)
    }
}
