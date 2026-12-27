//! The text field of a view, with the buttons that submit its text.

use super::*;
use gpui::{
    EventEmitter,
    component::{
        Disableable as _,
        button::{Button, ButtonVariants as _},
        input::{Enter, Textarea, TextareaState},
    },
};
use retrowork_platform::InputAction;

/// The fewest and the most rows that a field for several lines shows at once.
const TEXT_ROWS: (usize, usize) = (3, 8);

/// The field of a view and the model that it was last drawn from.
pub(super) struct ViewInput {
    field: Field,
    model: InputModel,
    _subscription: Subscription,
}

/// The state of a field for one line or for several.
#[derive(Clone)]
pub(super) enum Field {
    Line(Entity<InputState>),
    Text(Entity<TextareaState>),
}

impl Field {
    fn value(&self, cx: &App) -> String {
        match self {
            Self::Line(state) => state.read(cx).value(),
            Self::Text(state) => state.read(cx).value(),
        }
        .to_string()
    }

    /// Replaces the text without reporting an edit.
    fn set_value(&self, text: String, window: &mut Window, cx: &mut App) {
        match self {
            Self::Line(state) => state.update(cx, |state, cx| state.set_value(text, window, cx)),
            Self::Text(state) => state.update(cx, |state, cx| state.set_value(text, window, cx)),
        }
    }

    fn set_placeholder(&self, text: String, window: &mut Window, cx: &mut App) {
        match self {
            Self::Line(state) => {
                state.update(cx, |state, cx| state.set_placeholder(text, window, cx));
            }
            Self::Text(state) => {
                state.update(cx, |state, cx| state.set_placeholder(text, window, cx));
            }
        }
    }

    pub(super) fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self {
            Self::Line(state) => state.focus_handle(cx),
            Self::Text(state) => state.focus_handle(cx),
        }
    }
}

impl Workbench {
    /// The field of `view`, made on first use and brought up to date with
    /// `model`.
    pub(super) fn prepare_view_input(
        &mut self,
        view: &ViewId,
        model: &InputModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Field {
        if let Some(input) = self.submitted_inputs.get_mut(view) {
            let old = std::mem::replace(&mut input.model, model.clone());
            if old.revision != model.revision {
                (input.field).set_value(model.initial_text.clone(), window, cx);
            }
            if old.placeholder != model.placeholder {
                (input.field).set_placeholder(model.placeholder.clone(), window, cx);
            }
            return input.field.clone();
        }
        let (field, subscription) = if model.multi_line {
            let (fewest, most) = TEXT_ROWS;
            let state = cx.new(|cx| TextareaState::new(window, cx).auto_grow(fewest, most));
            let subscription = Self::watch_view_input(&state, view, window, cx);
            (Field::Text(state), subscription)
        } else {
            let state = cx.new(|cx| InputState::new(window, cx));
            let subscription = Self::watch_view_input(&state, view, window, cx);
            (Field::Line(state), subscription)
        };
        field.set_value(model.initial_text.clone(), window, cx);
        field.set_placeholder(model.placeholder.clone(), window, cx);
        self.submitted_inputs.insert(
            view.clone(),
            ViewInput {
                field: field.clone(),
                model: model.clone(),
                _subscription: subscription,
            },
        );
        field
    }

    fn watch_view_input<S: EventEmitter<InputEvent>>(
        state: &Entity<S>,
        view: &ViewId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        let view = view.clone();
        cx.subscribe_in(state, window, move |this, _, event, window, cx| {
            this.view_input_event(&view, event, window, cx);
        })
    }

    /// Reports an edit to a view whose buttons submit the text, and Enter to
    /// any view. In a field for several lines Enter alone starts a line, and
    /// Ctrl+Enter submits.
    fn view_input_event(
        &mut self,
        view: &ViewId,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self.submitted_inputs.get(view) else {
            return;
        };
        let (field, text) = (input.field.clone(), input.field.value(cx));
        let target = ViewTarget::View(view.clone());
        match event {
            InputEvent::Change if !input.model.actions.is_empty() => {
                self.view_event(&target, ViewEvent::InputEdited(text), window, cx);
            }
            InputEvent::PressEnter { secondary, .. } if *secondary == input.model.multi_line => {
                let clear = input.model.clear_on_submit;
                let accepted =
                    self.view_event(&target, ViewEvent::InputSubmitted(text), window, cx);
                if accepted && clear {
                    field.set_value(String::new(), window, cx);
                }
            }
            _ => {}
        }
    }

    /// The input field above a docked view's content, if it has one.
    pub(super) fn render_view_input(
        &mut self,
        prefix: &str,
        target: &ViewTarget,
        model: Option<&InputModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let (ViewTarget::View(view), Some(model)) = (target, model) else {
            return None;
        };
        let field = self.prepare_view_input(view, model, window, cx);
        let probe = Probe::new(
            format!("{prefix}.input"),
            Role::TextField,
            model.placeholder.clone(),
        )
        .value(field.value(cx))
        .focused(field.focus_handle(cx).is_focused(window))
        .element(&self.frame);
        let buttons: Vec<_> = (model.actions.iter().enumerate())
            .map(|(index, action)| {
                let leading = model.multi_line && index == 0;
                self.view_input_button(prefix, target, &field, action, leading, cx)
            })
            .collect();
        let text = match &field {
            Field::Line(state) => Input::new(state).small().into_any_element(),
            Field::Text(state) => Textarea::new(state).small().into_any_element(),
        };
        let caption = model.caption.clone().map(|caption| {
            let id = format!("{prefix}.input.caption");
            div()
                .relative()
                .w_full()
                .truncate()
                .text_sm()
                .child(caption.clone())
                .child(Probe::new(id, Role::Text, caption).element(&self.frame))
        });
        // What comes and goes below a line leaves the line where it is.
        let (above, below) = match model.multi_line {
            true => (caption, None),
            false => (None, caption),
        };
        Some(
            div()
                .flex_none()
                .flex()
                // In a narrow dock the field and the buttons take a row each.
                .flex_wrap()
                .items_center()
                .gap_x_2()
                .gap_y_1()
                .px_2()
                .py_1()
                .bg(chrome())
                .border_b_1()
                .border_color(border_light())
                .children(above)
                .child(
                    div()
                        .relative()
                        // The field handles the key itself. Without this, a
                        // command with the same shortcut would run as well.
                        .on_action(|_: &Enter, _, _| {})
                        .map(|place| {
                            if model.multi_line {
                                place.w_full()
                            } else {
                                place.flex_1().min_w(px(160.))
                            }
                        })
                        .child(text)
                        .child(probe),
                )
                .children(buttons)
                .children(below),
        )
    }

    /// A button that submits the text of a view's field. The `leading` one
    /// takes the free width of its row.
    fn view_input_button(
        &self,
        prefix: &str,
        target: &ViewTarget,
        field: &Field,
        action: &InputAction,
        leading: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = format!("{prefix}.input.{}", action.id);
        let probe = Probe::new(&id, Role::Button, action.label.clone())
            .disabled_reason((!action.enabled).then(|| "Action unavailable".into()))
            .element(&self.frame);
        let (target, field, name) = (target.clone(), field.clone(), action.id);
        let button = Button::new(eid(id.clone()))
            .label(action.label.clone())
            .small()
            .when(leading, |button| button.primary().w_full())
            .disabled(!action.enabled)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                let event = ViewEvent::InputAction {
                    action: name.to_owned(),
                    text: field.value(cx),
                };
                this.activated(&id);
                this.view_event(&target, event, window, cx);
            }));
        div()
            .relative()
            .map(|place| {
                if leading {
                    place.flex_1()
                } else {
                    place.flex_none()
                }
            })
            .child(button)
            .child(probe)
    }
}
