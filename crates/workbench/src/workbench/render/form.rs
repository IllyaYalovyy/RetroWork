//! Forms: the fields of a view, drawn with the controls of the component
//! library.
//!
//! A text reaches the view when Enter is pressed or the keyboard leaves its
//! field, and in any case before anything else that the user does in the view.
//! A text that the view refuses therefore holds up the rest until it is
//! corrected, or taken back with Escape.

use super::*;
use crate::workbench::menus::ChoiceRow;
use gpui::{
    Anchor, FontWeight,
    component::{
        Sizable as _,
        checkbox::Checkbox,
        form::{Field, Form},
        h_resizable,
        input::{Enter, Escape},
        resizable_panel,
        scroll::ScrollableElement as _,
        switch::Switch,
    },
    rems,
};
use retrowork_platform::{FieldInput, FieldValue, FormField, FormModel, FormSection, InputAction};

/// The room for the names of the fields.
const LABEL_WIDTH: f32 = 150.;
/// The width that a tree beside a form has at first, the least and the most.
const TREE_WIDTH: f32 = 240.;
const TREE_WIDTHS: (f32, f32) = (160., 420.);

/// What the user made of the forms on screen that their views do not have.
#[derive(Default)]
pub(in crate::workbench) struct Forms {
    /// The text fields, by element id.
    texts: BTreeMap<String, FormText>,
    /// Why a view refused a value, by the element id of its field.
    refused: BTreeMap<String, String>,
    /// Why a view refused what the button pressed last is for.
    refusal: Option<(ViewTarget, String)>,
}

/// A text field of a form.
struct FormText {
    target: ViewTarget,
    /// The id that the view has for the field.
    field: String,
    input: Entity<InputState>,
    /// The value that the view had for the field when it was drawn last. There
    /// is none after the view took a new one, which it may have changed.
    given: Option<String>,
    _events: Subscription,
}

impl FormText {
    /// The text in the field, if it is not the value of the view.
    fn draft(&self, cx: &App) -> Option<String> {
        let text = self.input.read(cx).value();
        let given = self.given.as_deref()?;
        (text != given).then(|| text.to_string())
    }
}

/// The place of a field: its element id, its view and its id there.
#[derive(Clone)]
struct Place {
    id: String,
    target: ViewTarget,
    field: String,
}

impl Workbench {
    /// A tree and beside it the form about its selected row.
    pub(super) fn render_tree_form(
        &mut self,
        prefix: String,
        target: ViewTarget,
        (tree, form): (TreeModel, FormModel),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let subject = tree.selected.clone().unwrap_or_default();
        let form = self.render_form(&prefix, &target, &subject, form, window, cx);
        let parts = h_resizable(eid(format!("{prefix}.beside")));
        let tree = self.render_tree(prefix, target, tree, window, cx);
        let (least, most) = TREE_WIDTHS;
        let beside = resizable_panel()
            .size(px(TREE_WIDTH))
            .size_range(px(least)..px(most));
        parts
            .child(beside.child(tree))
            .child(resizable_panel().child(form))
            .into_any_element()
    }

    /// The fields of a view below their title and buttons. They are scrolled to
    /// the top whenever they are about another `subject`.
    fn render_form(
        &mut self,
        prefix: &str,
        target: &ViewTarget,
        subject: &str,
        form: FormModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = format!("{prefix}.form");
        let refusal = self.forms.refusal.as_ref();
        let refusal = refusal.filter(|(view, _)| view == target);
        let refused = refusal.map(|(_, reason)| reason.clone()).or(form.problem);
        let title = Probe::new(format!("{name}.title"), Role::Text, form.title.clone());
        let title = div()
            .relative()
            .flex_1()
            .min_w(px(LABEL_WIDTH))
            .truncate()
            .text_size(px(FONT_SIZE + 3.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(form.title)
            .child(title.element(&self.frame));
        let head = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(title)
            .children(self.form_buttons(prefix, target, &form.actions, cx));
        let sections: Vec<_> = (form.sections.into_iter())
            .map(|section| self.form_section(prefix, target, section, window, cx))
            .collect();
        let sections = div()
            .flex()
            .flex_col()
            .gap_3()
            .pr_3()
            .pb_2()
            .children(sections);
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .pl_3()
            .child(head)
            .children(form.detail.map(muted))
            .children(refused.map(|reason| problem(&name, reason, &self.frame)))
            .child(
                div().flex_1().min_h_0().child(
                    div()
                        .id(eid(format!("{name}.{subject}")))
                        .size_full()
                        .child(sections)
                        .overflow_y_scrollbar(),
                ),
            )
            .into_any_element()
    }

    /// Buttons of a view that send [`ViewEvent::InputAction`] without a text.
    pub(super) fn form_buttons(
        &self,
        prefix: &str,
        target: &ViewTarget,
        actions: &[InputAction],
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        (actions.iter())
            .map(|action| {
                let id = format!("{prefix}.button.{}", action.id);
                let probe = Probe::new(&id, Role::Button, action.label.clone())
                    .disabled_reason((!action.enabled).then(|| "Action unavailable".into()));
                let pressed = cx.listener({
                    let (id, target, name) = (id.clone(), target.clone(), action.id);
                    move |this, _: &ClickEvent, window, cx| {
                        this.press_form_button(&id, &target, name, window, cx);
                    }
                });
                div()
                    .relative()
                    .flex_none()
                    .child(
                        Button::new(eid(id))
                            .label(action.label.clone())
                            .small()
                            .disabled(!action.enabled)
                            .on_click(pressed),
                    )
                    .child(probe.element(&self.frame))
            })
            .collect()
    }

    fn form_section(
        &mut self,
        prefix: &str,
        target: &ViewTarget,
        section: FormSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let title = section.title.map(|title| {
            div()
                .py_1()
                .border_b_1()
                .border_color(border())
                .font_weight(FontWeight::SEMIBOLD)
                .child(title)
        });
        let fields: Vec<_> = (section.fields.into_iter())
            .map(|field| self.form_field(prefix, target, field, window, cx))
            .collect();
        let fields = Form::horizontal()
            .small()
            .label_width(px(LABEL_WIDTH))
            .label_text_size(rems(FONT_SIZE / 16.))
            .children(fields);
        let section = div().flex().flex_col().gap_2();
        section.children(title).child(fields)
    }

    /// A field: its name, its control, and below that what the value is for and
    /// why the last one was refused.
    fn form_field(
        &mut self,
        prefix: &str,
        target: &ViewTarget,
        field: FormField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Field {
        let label = field.label.clone();
        let place = Place {
            id: format!("{prefix}.field.{}", field.id),
            target: target.clone(),
            field: field.id,
        };
        // The check boxes may need more than one line.
        let several = matches!(field.value, FieldValue::AnyOf(_));
        let control = match field.value {
            FieldValue::Text { text, hint, secret } => {
                let input = self.form_text(&place, text, hint, secret, window, cx);
                self.form_text_field(&place, label, &input, secret, window, cx)
            }
            FieldValue::Switch(on) => self.form_switch(&place, label, on, cx),
            FieldValue::OneOf {
                options,
                chosen,
                otherwise,
            } => {
                let shown = chosen.and_then(|index| options.get(index).cloned());
                let shown = shown.unwrap_or(otherwise);
                self.form_choice(&place, &label, shown, (options, chosen), cx)
            }
            FieldValue::AnyOf(options) => self.form_checks(&place, options, cx),
        };
        let refused = self.forms.refused.get(&place.id).cloned();
        let (detail, frame) = (field.detail, Rc::clone(&self.frame));
        let below = move |_: &mut Window, _: &mut App| {
            let refused = refused.clone();
            div()
                .text_size(px(FONT_SIZE))
                .children(detail.clone().map(muted))
                .children(refused.map(|reason| problem(&place.id, reason, &frame)))
        };
        Field::new()
            .label(field.label)
            .child(control.relative())
            .description_fn(below)
            .when(several, Field::items_start)
    }
}

/// Text that explains, less marked than what it explains.
fn muted(text: String) -> Div {
    div().text_color(text_muted()).child(text)
}

/// Why something was refused, below the element `id`.
fn problem(id: &str, reason: String, frame: &SharedFrame) -> Div {
    let probe = Probe::new(format!("{id}.problem"), Role::Text, reason.clone());
    div()
        .relative()
        .text_color(tone(Tone::Error))
        .child(reason)
        .child(probe.element(frame))
}

fn on_or_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

/// The controls of the fields.
impl Workbench {
    fn form_text_field(
        &self,
        place: &Place,
        label: String,
        input: &Entity<InputState>,
        secret: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = input.read(cx);
        let value = match state.value() {
            text if secret && !text.is_empty() => "hidden".to_owned(),
            text => text.to_string(),
        };
        let probe = Probe::new(&place.id, Role::TextField, label)
            .value(value)
            .focused(state.focus_handle(cx).is_focused(window));
        let id = place.id.clone();
        let take_back = cx.listener(move |this, _: &Escape, window, cx| {
            if !this.take_back(&id, window, cx) {
                cx.propagate();
            }
        });
        div()
            .w_full()
            // The field handles the key itself. Without this, it would press
            // the button of a dialog, too.
            .on_action(|_: &Enter, _, _| {})
            .on_action(take_back)
            .child(
                Input::new(input)
                    .small()
                    .when(secret, |input| input.mask_toggle()),
            )
            .child(probe.element(&self.frame))
    }

    fn form_switch(&self, place: &Place, label: String, on: bool, cx: &mut Context<Self>) -> Div {
        let probe = Probe::new(&place.id, Role::Button, label.clone()).value(on_or_off(on));
        let switch = Switch::new(eid(place.id.clone())).small().checked(on);
        let place = place.clone();
        let switched = cx.listener(move |this, on: &bool, window, cx| {
            this.change_field(&place, FieldInput::Switch(*on), window, cx);
        });
        let switch = switch.accessibility_label(label).on_click(switched);
        div().flex().child(
            div()
                .relative()
                .child(switch)
                .child(probe.element(&self.frame)),
        )
    }

    /// A button with the text `shown`, which opens a list of the options.
    fn form_choice(
        &self,
        place: &Place,
        label: &str,
        shown: String,
        (options, chosen): (Vec<String>, Option<usize>),
        cx: &mut Context<Self>,
    ) -> Div {
        let probe = Probe::new(&place.id, Role::Button, label).value(shown.clone());
        let rows: Vec<ChoiceRow> = (options.into_iter().enumerate())
            .map(|(index, option)| {
                ChoiceRow::new(
                    format!("{}.{index}", place.id),
                    option,
                    chosen == Some(index),
                )
            })
            .collect();
        let (owner, frame) = (cx.weak_entity(), Rc::clone(&self.frame));
        let opened = place.clone();
        let button = Button::new(eid(place.id.clone()))
            .outline()
            .small()
            .accessibility_label(format!("{label}: {shown}"))
            .label(shown)
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, window, _| {
                let height = window.viewport_size().height - px(CHROME_HEIGHT);
                let menu = menu.scrollable(true).max_h(height);
                (rows.iter().enumerate()).fold(menu, |menu, (index, row)| {
                    let (owner, place) = (owner.clone(), opened.clone());
                    let choose = move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        let _ = owner.update(cx, |this, cx| {
                            this.change_field(&place, FieldInput::Option(index), window, cx);
                        });
                    };
                    menu.item(row.clone().item(Rc::clone(&frame)).on_click(choose))
                })
            });
        div().max_w_full().flex().child(
            div()
                .relative()
                .child(button)
                .child(probe.element(&self.frame)),
        )
    }

    /// A check box for each option, side by side as far as there is room.
    fn form_checks(
        &self,
        place: &Place,
        options: Vec<(String, bool)>,
        cx: &mut Context<Self>,
    ) -> Div {
        let boxes: Vec<_> = (options.into_iter().enumerate())
            .map(|(index, (option, on))| {
                let id = format!("{}.{index}", place.id);
                let probe = Probe::new(&id, Role::Button, option.clone()).value(on_or_off(on));
                let place = place.clone();
                let switched = cx.listener(move |this, _: &bool, window, cx| {
                    this.change_field(&place, FieldInput::Option(index), window, cx);
                });
                let check = Checkbox::new(eid(id)).small().label(option).checked(on);
                div()
                    .relative()
                    .flex_none()
                    .child(check.on_click(switched))
                    .child(probe.element(&self.frame))
            })
            .collect();
        div().flex().flex_wrap().gap_x_4().gap_y_1().children(boxes)
    }
}

/// How what the user made of a form reaches its view.
impl Workbench {
    /// The text field at `place`, made on first use. It takes the value `text`
    /// of the view when that changed, and keeps what the user typed otherwise.
    fn form_text(
        &mut self,
        place: &Place,
        text: String,
        hint: String,
        secret: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(known) = self.forms.texts.get_mut(&place.id) {
            let input = known.input.clone();
            if known.given.as_ref() == Some(&text) {
                return input;
            }
            known.given = Some(text.clone());
            input.update(cx, |input, cx| {
                if input.value() != text {
                    input.set_value(text, window, cx);
                }
                input.set_masked(secret, window, cx);
            });
            return input;
        }
        let input = cx.new(|cx| {
            let input = InputState::new(window, cx).placeholder(hint);
            input.default_value(text.clone()).masked(secret)
        });
        let id = place.id.clone();
        let events = cx.subscribe_in(&input, window, move |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.send_text(&id, window, cx);
            }
        });
        let made = FormText {
            target: place.target.clone(),
            field: place.field.clone(),
            input: input.clone(),
            given: Some(text),
            _events: events,
        };
        self.forms.texts.insert(place.id.clone(), made);
        input
    }

    /// Sends an event to the view of a form and returns why it was refused.
    fn tell_view(
        &mut self,
        control: &str,
        target: &ViewTarget,
        event: ViewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        if self.shutdown.is_some() {
            return None;
        }
        self.forms.refusal = None;
        self.activated(control);
        let refused = self.platform.form_event(target, event).err();
        self.after_change(window, cx);
        refused.map(|reason| reason.to_string())
    }

    fn press_form_button(
        &mut self,
        id: &str,
        target: &ViewTarget,
        action: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.send_texts(target, window, cx) {
            return;
        }
        let pressed = ViewEvent::InputAction {
            action: action.to_owned(),
            text: String::new(),
        };
        let refused = self.tell_view(id, target, pressed, window, cx);
        self.forms.refusal = refused.map(|reason| (target.clone(), reason));
    }

    /// Sends the new value of a field without a text to its view.
    fn change_field(
        &mut self,
        place: &Place,
        input: FieldInput,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.send_texts(&place.target, window, cx) {
            self.send_field(place, input, window, cx);
        }
    }

    /// Sends the new value of a field to its view, and keeps the reason if that
    /// refuses it. Returns whether the view took it.
    fn send_field(
        &mut self,
        place: &Place,
        input: FieldInput,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = ViewEvent::FieldChanged(place.field.clone(), input);
        match self.tell_view(&place.id, &place.target, changed, window, cx) {
            Some(reason) => {
                self.forms.refused.insert(place.id.clone(), reason);
                false
            }
            None => {
                self.forms.refused.remove(&place.id);
                true
            }
        }
    }

    /// Sends the text of the field `id` to its view if the user changed it.
    /// Returns whether the view has it.
    fn send_text(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.forms.texts.get(id) else {
            return true;
        };
        let Some(draft) = text.draft(cx) else {
            self.forms.refused.remove(id);
            return true;
        };
        let place = Place {
            id: id.to_owned(),
            target: text.target.clone(),
            field: text.field.clone(),
        };
        let taken = self.send_field(&place, FieldInput::Text(draft), window, cx);
        if taken && let Some(text) = self.forms.texts.get_mut(id) {
            text.given = None;
        }
        taken
    }

    /// Sends all texts that the user changed in the form of `target`. If the
    /// view refuses one, this gives the keyboard to its field and returns
    /// `false`.
    pub(in crate::workbench) fn send_texts(
        &mut self,
        target: &ViewTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.forms.refusal = None;
        let changed: Vec<String> = (self.forms.texts.iter())
            .filter(|(_, text)| text.target == *target && text.draft(cx).is_some())
            .map(|(id, _)| id.clone())
            .collect();
        let refused = changed.iter().find(|id| !self.send_text(id, window, cx));
        let Some(text) = refused.and_then(|id| self.forms.texts.get(id)) else {
            return true;
        };
        let input = text.input.clone();
        input.update(cx, |input, cx| input.focus(window, cx));
        false
    }

    /// Puts the value of the view back into the text field `id`. Returns `false`
    /// if the field shows that already.
    fn take_back(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.forms.texts.get(id) else {
            return false;
        };
        let (Some(_), Some(given)) = (text.draft(cx), text.given.clone()) else {
            return false;
        };
        let input = text.input.clone();
        input.update(cx, |input, cx| input.set_value(given, window, cx));
        self.forms.refused.remove(id);
        cx.notify();
        true
    }

    /// Forgets the fields of the form in `view`, which is closed.
    pub(in crate::workbench) fn forget_form(&mut self, view: &ViewId) {
        let prefix = format!("view.{view}.");
        (self.forms.texts).retain(|id, _| !id.starts_with(&prefix));
        (self.forms.refused).retain(|id, _| !id.starts_with(&prefix));
        self.forms.refusal = None;
    }

    /// Gives the keyboard to the text field `field` of the form in `view` and
    /// selects its text.
    pub(in crate::workbench) fn enter_form_field(
        &mut self,
        view: ViewId,
        field: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let content = self.platform.view_content(&view);
        let Some(ViewContent::TreeForm(_, form)) = content else {
            return;
        };
        let mut fields = (form.sections.into_iter()).flat_map(|section| section.fields);
        let Some(FieldValue::Text { text, hint, secret }) =
            (fields.find(|it| it.id == field)).map(|field| field.value)
        else {
            return;
        };
        let place = Place {
            id: format!("view.{view}.field.{field}"),
            target: ViewTarget::View(view),
            field,
        };
        let input = self.form_text(&place, text, hint, secret, window, cx);
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    }
}
