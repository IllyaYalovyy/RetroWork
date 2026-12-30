//! Forms: the fields of a view, drawn with the controls of the component
//! library.
//!
//! A text reaches the view when Enter is pressed or the keyboard leaves its
//! field, and in any case before anything else that the user does in the view.
//! A text that the view refuses therefore holds up the rest until it is
//! corrected, or taken back with Escape. A key that runs a command sends the
//! texts, too, but does not wait for a correction.
//!
//! The bar above a list has the same controls in a smaller size. Its texts reach
//! the view with every change, and Enter and the down arrow go to the list.

use super::*;
use crate::workbench::menus::ChoiceRow;
use gpui::{
    Anchor, Bounds, FontWeight,
    component::{
        Selectable as _, Sizable as _,
        checkbox::Checkbox,
        form::{Field, Form},
        h_resizable,
        input::{Enter, Escape, MoveDown},
        resizable_panel,
        scroll::ScrollableElement as _,
        switch::Switch,
    },
    point, rems,
};
use retrowork_platform::{
    BarModel, FieldInput, FieldValue, FormField, FormModel, FormSection, InputAction,
};

/// The room for the names of the fields, and the most that a text gets.
const LABEL_WIDTH: f32 = 150.;
const TEXT_WIDTH: f32 = 480.;
/// The least room for a text and for the summary in a bar.
const BAR_TEXT_WIDTH: f32 = 180.;
/// The width that a tree beside a form has at first, the least and the most.
const TREE_WIDTH: f32 = 240.;
const TREE_WIDTHS: (f32, f32) = (160., 420.);

/// What the user made of the forms on screen that their views do not have.
#[derive(Default)]
pub(in crate::workbench) struct Forms {
    /// The text fields, by element id.
    texts: BTreeMap<String, FormText>,
    /// Which view refused a value, and why, by the element id of its field.
    refused: BTreeMap<String, (ViewTarget, String)>,
    /// Why a view refused what the button pressed last is for.
    refusal: Option<(ViewTarget, String)>,
    /// The element id of the field that had the keyboard last.
    entered: String,
}

/// A text field of a form.
struct FormText {
    target: ViewTarget,
    /// The id that the view has for the field.
    field: String,
    input: Entity<InputState>,
    /// The value that the view had for the field when it was drawn last, or the
    /// one that it took since.
    given: String,
    _events: Subscription,
}

impl FormText {
    /// The text in the field, if it is not the value of the view.
    fn draft(&self, cx: &App) -> Option<String> {
        let text = self.input.read(cx).value();
        (text != self.given).then(|| text.to_string())
    }
}

/// The place of a field: its element id, its view and its id there.
#[derive(Clone)]
struct Place {
    id: String,
    target: ViewTarget,
    field: String,
}

impl Place {
    fn new(prefix: &str, target: &ViewTarget, field: &str) -> Self {
        Self {
            id: format!("{prefix}.field.{field}"),
            target: target.clone(),
            field: field.to_owned(),
        }
    }
}

/// When the text of a field reaches its view.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sent {
    WhenDone,
    WithEveryChange,
}

impl Workbench {
    /// The controls above the list named `prefix`, side by side as far as there
    /// is room.
    pub(super) fn render_list_bar(
        &mut self,
        prefix: &str,
        target: &ViewTarget,
        bar: BarModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let fields: Vec<_> = (bar.fields.into_iter())
            .map(|field| self.bar_field(prefix, target, field, window, cx))
            .collect();
        let buttons = self.form_buttons(prefix, target, &bar.actions, cx);
        self.enter_awaited_tree(prefix, target, bar.busy, window, cx);
        let line = |id, text: String, color| {
            // Old rows are told apart from those that answer the fields.
            let state = if bar.busy { "busy" } else { &*text };
            let probe = Probe::new(format!("{prefix}.{id}"), Role::Text, state);
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .truncate()
                .px_1()
                .text_color(color)
                .child(text)
                .child(probe.element(&self.frame))
        };
        let told = match (bar.problem, bar.summary) {
            (Some(problem), _) => Some(line("problem", problem, tone(Tone::Error))),
            (None, Some(summary)) if summary.is_empty() => Some(div()),
            (None, summary) => summary.map(|summary| line("summary", summary, text_muted())),
        };
        // The fields stay where they are while a button or a text comes or goes.
        let rest = (told.is_some() || !buttons.is_empty()).then(|| {
            div()
                .flex_1()
                .min_w(px(BAR_TEXT_WIDTH))
                .flex()
                .items_center()
                .gap_1()
                .children(buttons)
                .children(told)
        });
        div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .bg(chrome())
            .border_b_1()
            .border_color(border_light())
            .children(fields)
            .children(rest)
    }

    /// A field of a bar: a text has its name in it as long as it is empty, and a
    /// switch is a button with the icon of the field.
    fn bar_field(
        &mut self,
        prefix: &str,
        target: &ViewTarget,
        field: FormField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let place = Place::new(prefix, target, &field.id);
        let (label, icon) = (field.label, field.icon.and_then(toolbar::icon_named));
        match field.value {
            FieldValue::Text { text, hint, secret } => {
                let sent = Sent::WithEveryChange;
                let input = self.form_text(&place, text, (hint, secret), sent, window, cx);
                let probe = self.text_probe(&place, label, &input, secret, window, cx);
                let icon = icon.map(|icon| Icon::new(icon).text_color(text_muted()));
                let (list, view) = (prefix.to_owned(), target.clone());
                let to_list = cx.listener(move |this, _: &MoveDown, window, cx| {
                    this.enter_tree(&list, &view, window, cx);
                });
                let list = prefix.to_owned();
                div()
                    .flex_1()
                    .min_w(px(BAR_TEXT_WIDTH))
                    .capture_action(to_list)
                    .on_action(cx.listener(move |this, _: &Enter, window, cx| {
                        this.enter_tree_when_ready(&list, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &Escape, window, cx| {
                        (this.platform.shell_mut()).request_focus(FocusTarget::DocumentEditor);
                        this.after_change(window, cx);
                    }))
                    .child(
                        Input::new(&input)
                            .small()
                            .when_some(icon, |input, icon| input.prefix(icon)),
                    )
                    .child(probe.element(&self.frame))
            }
            FieldValue::Switch(on) => {
                let probe = Probe::new(&place.id, Role::Button, label.clone())
                    .value(on_or_off(on))
                    .selected(on);
                let tip = format!("{}.tooltip", place.id);
                let id = eid(place.id.clone());
                let switched = cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.change_field(&place, FieldInput::Switch(!on), window, cx);
                });
                let button = Button::new(id).small().ghost().selected(on);
                let button = match icon {
                    Some(icon) => button.icon(Icon::new(icon)),
                    None => button.label(label.clone()),
                };
                let button = div()
                    .id(eid(tip.clone()))
                    .tooltip(probed_tooltip(label, tip, &self.frame))
                    .child(button.on_click(switched));
                let button = div().flex_none().child(button);
                button.child(probe.element(&self.frame))
            }
            FieldValue::OneOf {
                options,
                chosen,
                otherwise,
            } => {
                let shown = chosen.and_then(|index| options.get(index).cloned());
                let shown = shown.unwrap_or(otherwise);
                self.form_choice(&place, &label, shown, (options, chosen), cx)
                    .flex_none()
            }
            FieldValue::AnyOf(options) => self.form_checks(&place, options, cx).flex_none(),
            FieldValue::Fixed(text) => self.fixed_value(&place, label, text).flex_none(),
        }
        .relative()
    }

    /// A field below a list that is narrowed by typing. Its name stands before a
    /// text, and options speak for themselves.
    pub(in crate::workbench) fn list_field(
        &mut self,
        prefix: &str,
        target: &ViewTarget,
        field: FormField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let place = Place::new(prefix, target, &field.id);
        let FieldValue::Text { text, hint, secret } = field.value else {
            return self.bar_field(prefix, target, field, window, cx);
        };
        let sent = Sent::WithEveryChange;
        let input = self.form_text(&place, text, (hint, secret), sent, window, cx);
        let probe = self.text_probe(&place, field.label.clone(), &input, secret, window, cx);
        let text = (div().relative().flex_1().min_w_0())
            .child(Input::new(&input).small())
            .child(probe.element(&self.frame));
        (div().flex().items_center().gap_2())
            .child(div().flex_none().child(field.label))
            .child(text)
    }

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
        let bar = tree.bar.iter().flat_map(|bar| &bar.fields);
        let fields = form.sections.iter().flat_map(|section| &section.fields);
        self.keep_fields(&prefix, bar.chain(fields));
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
        let part = eid(format!("{name}.{subject}"));
        let scroll = window.use_keyed_state(part.clone(), cx, |_, _| ScrollHandle::new());
        let scroll = scroll.read(cx).clone();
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
            .pt_1()
            .pr_3()
            .child(title)
            .children(self.form_buttons(prefix, target, &form.actions, cx));
        let sections: Vec<_> = (form.sections.into_iter())
            .map(|section| self.form_section(prefix, target, section, &scroll, window, cx))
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
                        .id(part)
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&scroll)
                        .child(sections)
                        .vertical_scrollbar(&scroll),
                ),
            )
            .into_any_element()
    }

    /// Buttons of a view that send [`ViewEvent::InputAction`] without a text.
    pub(in crate::workbench) fn form_buttons(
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
        scroll: &ScrollHandle,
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
            .map(|field| self.form_field(prefix, target, field, scroll, window, cx))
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
        scroll: &ScrollHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Field {
        let label = field.label.clone();
        let place = Place::new(prefix, target, &field.id);
        let keyboard = eid(format!("{}.keyboard", place.id));
        let keyboard = window.use_keyed_state(keyboard, cx, |_, cx| cx.focus_handle());
        let keyboard = keyboard.read(cx).clone();
        let reveal = self.is_entered(&place, &keyboard, window, cx);
        // The check boxes may need more than one line.
        let several = matches!(field.value, FieldValue::AnyOf(_));
        let is_text = matches!(field.value, FieldValue::Text { .. });
        let control = match field.value {
            FieldValue::Text { text, hint, secret } => {
                let input =
                    self.form_text(&place, text, (hint, secret), Sent::WhenDone, window, cx);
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
            FieldValue::Fixed(text) => self.fixed_value(&place, label, text),
        };
        let control = match field.reset {
            Some(name) => {
                let (id, place) = (format!("{}.reset", place.id), place.clone());
                let reset =
                    self.icon_button(id, IconName::Undo2, name, cx, move |this, window, cx| {
                        this.change_field(&place, FieldInput::Default, window, cx);
                    });
                let control = div()
                    .min_w_0()
                    .when(is_text, |it| it.flex_1().max_w(px(TEXT_WIDTH)))
                    .child(control.relative());
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(control)
                    .child(reset)
            }
            None => control,
        };
        let refused = self.forms.refused.get(&place.id);
        let refused = refused.filter(|(view, _)| view == target);
        let refused = refused.map(|(_, reason)| reason.clone());
        let (detail, frame) = (field.detail, Rc::clone(&self.frame));
        let below = move |_: &mut Window, _: &mut App| {
            let refused = refused.clone();
            div()
                .text_size(px(FONT_SIZE))
                .children(detail.clone().map(muted))
                .children(refused.map(|reason| problem(&place.id, reason, &frame)))
        };
        let reveal = reveal.then(|| {
            let (scroll, form) = (scroll.clone(), cx.weak_entity());
            let place = move |bounds, window: &mut Window, cx: &mut App| {
                if scroll_into_view(&scroll, bounds) {
                    // The form has its new place in the next frame.
                    window.defer(cx, move |_, cx| {
                        let _ = form.update(cx, |_, cx| cx.notify());
                    });
                }
            };
            canvas(place, |_, _, _, _| {}).absolute().inset_0()
        });
        let control = control.relative().track_focus(&keyboard).children(reveal);
        Field::new()
            .label(field.label)
            .child(control)
            .description_fn(below)
            .when(several, Field::items_start)
    }
}

/// Scrolls a form as far as needed to show an element with these bounds, and a
/// little more of what is beside it. Returns whether that moves the form.
fn scroll_into_view(scroll: &ScrollHandle, element: Bounds<Pixels>) -> bool {
    let (shown, margin) = (scroll.bounds(), px(ROW_HEIGHT));
    let above = shown.top() - (element.top() - margin);
    let below = (element.bottom() + margin) - shown.bottom();
    let by = if above > px(0.) {
        above
    } else {
        -below.max(px(0.))
    };
    let from = scroll.offset();
    let to = (from.y + by).clamp(-scroll.max_offset().y, px(0.));
    scroll.set_offset(point(from.x, to));
    to != from.y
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
    fn text_probe(
        &self,
        place: &Place,
        label: String,
        input: &Entity<InputState>,
        secret: bool,
        window: &Window,
        cx: &App,
    ) -> Probe {
        let state = input.read(cx);
        let value = match state.value() {
            text if secret && !text.is_empty() => "hidden".to_owned(),
            text => text.to_string(),
        };
        Probe::new(&place.id, Role::TextField, label)
            .value(value)
            .focused(state.focus_handle(cx).is_focused(window))
    }

    fn form_text_field(
        &self,
        place: &Place,
        label: String,
        input: &Entity<InputState>,
        secret: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let probe = self.text_probe(place, label, input, secret, window, cx);
        let id = place.id.clone();
        let take_back = cx.listener(move |this, _: &Escape, window, cx| {
            if !this.take_back(&id, window, cx) {
                cx.propagate();
            }
        });
        div()
            .w_full()
            .max_w(px(TEXT_WIDTH))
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

    fn fixed_value(&self, place: &Place, label: String, text: String) -> Div {
        let probe = Probe::new(&place.id, Role::Property, label).value(text.clone());
        div().child(text).child(probe.element(&self.frame))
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
        (hint, secret): (String, bool),
        sent: Sent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let known = self.forms.texts.get_mut(&place.id);
        // A closed document may have had such a field, too.
        if let Some(known) = known.filter(|known| known.target == place.target) {
            let input = known.input.clone();
            if known.given == text {
                return input;
            }
            known.given.clone_from(&text);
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
            let is_done = matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur);
            let is_change = matches!(event, InputEvent::Change);
            if is_done || (is_change && sent == Sent::WithEveryChange) {
                this.send_text(&id, window, cx);
            }
        });
        let made = FormText {
            target: place.target.clone(),
            field: place.field.clone(),
            input: input.clone(),
            given: text,
            _events: events,
        };
        self.forms.texts.insert(place.id.clone(), made);
        input
    }

    /// Whether a key just brought the keyboard to the field at `place`, whose
    /// controls are within `controls`. A click is on something that is in view.
    fn is_entered(
        &mut self,
        place: &Place,
        controls: &FocusHandle,
        window: &Window,
        cx: &App,
    ) -> bool {
        let entered = &mut self.forms.entered;
        let was_there = *entered == place.id;
        match controls.contains_focused(window, cx) {
            true if !was_there => {
                entered.clone_from(&place.id);
                window.last_input_was_keyboard()
            }
            has_keyboard => {
                if was_there && !has_keyboard {
                    entered.clear();
                }
                false
            }
        }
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
                let refused = (place.target.clone(), reason);
                self.forms.refused.insert(place.id.clone(), refused);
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
        let taken = self.send_field(&place, FieldInput::Text(draft.clone()), window, cx);
        if taken && let Some(text) = self.forms.texts.get_mut(id) {
            text.given = draft;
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

    /// Sends all texts that the user changed in any form, before a command runs
    /// that may close the form or use its values.
    pub(in crate::workbench) fn send_all_texts(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed: Vec<String> = (self.forms.texts.iter())
            .filter(|(_, text)| text.draft(cx).is_some())
            .map(|(id, _)| id.clone())
            .collect();
        for id in changed {
            self.send_text(&id, window, cx);
        }
    }

    /// Puts the value of the view back into the text field `id`. Returns `false`
    /// if the field shows that already.
    fn take_back(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.forms.texts.get(id) else {
            return false;
        };
        if text.draft(cx).is_none() {
            return false;
        }
        let (given, input) = (text.given.clone(), text.input.clone());
        input.update(cx, |input, cx| input.set_value(given, window, cx));
        self.forms.refused.remove(id);
        cx.notify();
        true
    }

    /// Forgets the fields of the view named `prefix` other than `fields`, which
    /// it has now. A text that the user can no longer see must not hold up the
    /// rest, nor reach what the view is about later.
    fn keep_fields<'a>(&mut self, prefix: &str, fields: impl Iterator<Item = &'a FormField>) {
        let prefix = format!("{prefix}.field.");
        let shown: Vec<&str> = fields.map(|field| field.id.as_str()).collect();
        let is_kept =
            |id: &String| (id.strip_prefix(&prefix)).is_none_or(|field| shown.contains(&field));
        self.forms.texts.retain(|id, _| is_kept(id));
        self.forms.refused.retain(|id, _| is_kept(id));
    }

    /// Forgets the fields of the form in `view`, which is closed.
    pub(in crate::workbench) fn forget_form(&mut self, view: &ViewId) {
        let prefix = format!("view.{view}.");
        (self.forms.texts).retain(|id, _| !id.starts_with(&prefix));
        (self.forms.refused).retain(|id, _| !id.starts_with(&prefix));
        self.forms.refusal = None;
    }

    /// Gives the keyboard to the text field `field` of the form in `target`, or of
    /// the bar above its list, and selects its text.
    pub(in crate::workbench) fn enter_form_field(
        &mut self,
        target: ViewTarget,
        field: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (prefix, content) = match &target {
            ViewTarget::View(view) => (format!("view.{view}"), self.platform.view_content(view)),
            ViewTarget::Document(document) => (
                self.focused_prefix().to_owned(),
                self.platform.document_content(*document),
            ),
        };
        let (bar, sections) = match content {
            Some(ViewContent::TreeForm(tree, form)) => (tree.bar, form.sections),
            Some(content) => (content.into_tree().and_then(|tree| tree.bar), Vec::new()),
            None => return,
        };
        let above = (bar.into_iter().flat_map(|bar| bar.fields))
            .map(|field| (field.id, field.value, Sent::WithEveryChange));
        let beside = (sections.into_iter().flat_map(|section| section.fields))
            .map(|field| (field.id, field.value, Sent::WhenDone));
        let found = above.chain(beside).find(|(id, ..)| *id == field);
        let Some((_, FieldValue::Text { text, hint, secret }, sent)) = found else {
            return;
        };
        let place = Place::new(&prefix, &target, &field);
        let input = self.form_text(&place, text, (hint, secret), sent, window, cx);
        // The view may be drawn for the first time only after this.
        self.focus_requested_frame = Some(self.frame.borrow().frame);
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    }
}
