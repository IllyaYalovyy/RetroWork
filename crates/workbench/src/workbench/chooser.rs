//! A list over the window that is narrowed by typing, such as the files of the
//! open projects. A module offers the rows; the list looks and works like the
//! command palette.

use super::*;
use gpui::{
    base::actions::{Cancel, Confirm},
    component::{
        IndexPath, Selectable as _,
        command::{Command, CommandItem, CommandState},
        input::Enter,
        kbd::Kbd,
    },
};
use palette::{key_text, marked};
use retrowork_platform::{ChooserCommand, ChooserModel, ChooserRow};

/// The most room that fields below the list take in a window of ordinary width.
const FIELDS_HEIGHT: f32 = 96.;

/// The list while it is open.
pub(super) struct OpenChooser {
    view: ViewId,
    state: Entity<CommandState>,
    /// The number of the text that its module has put into the field.
    change: u64,
}

impl Workbench {
    /// Opens the list of `view` without any text.
    pub(super) fn show_chooser(
        &mut self,
        view: ViewId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_menus(window, cx);
        let state = self.open_list(
            view.as_str(),
            Self::render_chooser,
            Self::close_chooser,
            window,
            cx,
        );
        self.chooser = Some(OpenChooser {
            view,
            state,
            change: 0,
        });
        self.change_chooser_text(window, cx);
    }

    /// Puts the text of the module into the field, if it has a new one.
    pub(super) fn change_chooser_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.chooser_model().and_then(|model| model.typed);
        if let Some((chooser, typed)) = self.chooser.as_mut().zip(typed)
            && chooser.change != typed.change
        {
            chooser.change = typed.change;
            (chooser.state).update(cx, |state, cx| state.set_query(typed.text, window, cx));
        }
    }

    /// Closes the list, which returns the keyboard to what had it.
    pub(super) fn close_chooser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chooser) = self.chooser.take() else {
            return;
        };
        self.platform.close_dialog();
        window.close_dialog(cx);
        self.forget_form(&chooser.view);
        let view = chooser.view.as_str();
        (self.platform.shell_mut().trace_mut()).record("dialog.closed", view);
        // Key dispatch can redraw before a next-frame callback runs.
        self.dialog_open = false;
        self.after_change(window, cx);
    }

    /// Whether the module of the open list failed.
    pub(super) fn chooser_failed(&self) -> bool {
        (self.chooser.as_ref()).is_some_and(|chooser| {
            let content = self.platform.view_content(&chooser.view);
            matches!(content, Some(ViewContent::Failed(_)))
        })
    }

    /// What the module offers in the open list.
    fn chooser_model(&self) -> Option<ChooserModel> {
        match self.platform.view_content(&self.chooser.as_ref()?.view) {
            Some(ViewContent::Chooser(model)) => Some(model),
            _ => None,
        }
    }

    fn render_chooser(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let mut model = self.chooser_model()?;
        let chooser = self.chooser.as_ref()?;
        let state = chooser.state.clone();
        let prefix = format!("view.{}", chooser.view);
        let target = ViewTarget::View(chooser.view.clone());
        let fields: Vec<_> = (std::mem::take(&mut model.fields).into_iter())
            .map(|field| self.list_field(&prefix, &target, field, window, cx))
            .collect();
        let room = match fields.is_empty() {
            true => px(0.),
            false => px(FIELDS_HEIGHT),
        };
        let query = state.read(cx).query(cx);
        let highlighted = (state.read(cx).selected_index()).map_or(0, |index| index.row);
        let rows = (model.rows.iter().enumerate()).map(|(index, row)| {
            let id = format!("{prefix}.row.{index}");
            chooser_item(id, row.clone(), index == highlighted, &self.frame)
        });
        let (empty_id, empty_frame) = (format!("{prefix}.empty"), Rc::clone(&self.frame));
        let (typing, clicking) = (cx.weak_entity(), cx.weak_entity());
        let list = Command::new(&state)
            .items(rows)
            .filterable(false)
            .bordered(false)
            .max_h(
                (self
                    .palette_choices
                    .bounds(window.viewport_size().height - room))
                .1,
            )
            .placeholder(model.placeholder.clone())
            .empty({
                let text = model.empty_hint.clone();
                move |_, _, _| {
                    div()
                        .relative()
                        .py_4()
                        .px_3()
                        .text_size(px(FONT_SIZE))
                        .text_color(text_muted())
                        .child(text.clone())
                        .child(
                            Probe::new(empty_id.clone(), Role::Text, text.clone())
                                .element(&empty_frame),
                        )
                }
            })
            .on_query(move |text, window, cx| {
                let event = ViewEvent::FilterChanged(text.to_owned());
                let _ = typing.update(cx, |this, cx| this.chooser_event(event, window, cx));
            })
            // A click. Enter does not get this far.
            .on_confirm(move |index: IndexPath, window, cx| {
                let event = ViewEvent::RowActivate(index.row);
                let _ = clicking.update(cx, |this, cx| this.chooser_event(event, window, cx));
            });
        let focused = state.focus_handle(cx).is_focused(window);
        let chooser = div()
            .relative()
            .w_full()
            .capture_action(cx.listener(|this, _: &Cancel, window, cx| {
                cx.stop_propagation();
                this.close_chooser(window, cx);
            }))
            .capture_action(cx.listener(|this, _: &Confirm, window, cx| {
                cx.stop_propagation();
                this.submit_chooser(window, cx);
            }))
            .child(list)
            .children((!fields.is_empty()).then(|| self.chooser_fields(fields, cx)))
            .child(self.chooser_footer(&prefix, &model, cx))
            // The search field is the list's first row.
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(32.))
                    .child(
                        Probe::new(format!("{prefix}.query"), Role::TextField, "Search")
                            .value(query.to_string())
                            .focused(focused)
                            .element(&self.frame),
                    ),
            );
        Some(chooser.into_any_element())
    }

    /// The values that go along with the chosen row.
    fn chooser_fields(&self, fields: Vec<Div>, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(border())
            .text_size(px(FONT_SIZE))
            .on_action(cx.listener(|this, _: &Enter, window, cx| {
                this.submit_chooser(window, cx);
            }))
            .children(fields)
    }

    /// What the module says about the rows, and the commands it offers.
    fn chooser_footer(
        &self,
        prefix: &str,
        model: &ChooserModel,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let commands: Vec<_> = (model.commands.iter())
            .map(|offered| self.chooser_button(prefix, offered, cx))
            .collect();
        // Old rows are told apart from those that answer the typed text.
        let state = if model.busy { "busy" } else { &*model.summary };
        let summary = Probe::new(format!("{prefix}.summary"), Role::Text, state);
        div()
            .relative()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .pt_1()
            .border_t_1()
            .border_color(border())
            .text_size(px(12.))
            .text_color(text_muted())
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(model.summary.clone())
                    .child(summary.element(&self.frame)),
            )
            .children(commands)
            .child(
                (div().flex().flex_none().items_center().gap_1())
                    .child(Kbd::label(key_text("enter")))
                    .child(model.action.unwrap_or("Open")),
            )
    }

    fn chooser_button(
        &self,
        prefix: &str,
        offered: &ChooserCommand,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = format!("{prefix}.command.{}", offered.command);
        let on = (self.platform.command_checked(&offered.command)).unwrap_or_default();
        let title = (self.platform.contributions().command(&offered.command))
            .map_or(&offered.label, |command| &command.title);
        let chord = (self.keymap).chord(Scope::Workbench, &offered.command, None);
        let tooltip = match chord {
            Some(chord) => format!("{title} ({})", chord.display()),
            None => title.clone(),
        };
        let command = offered.command.clone();
        let button = Button::new(eid(id.clone()))
            .ghost()
            .xsmall()
            .label(offered.label.clone())
            .selected(on)
            .tooltip(SharedString::from(tooltip))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.run_chooser_command(&command, window, cx);
            }));
        (div().relative().flex_none().child(button)).child(
            Probe::new(id, Role::Button, &*offered.label)
                .selected(on)
                .element(&self.frame),
        )
    }

    /// Enter opens the highlighted row. If the rows do not answer the typed
    /// text yet, the module opens the first one that does.
    fn submit_chooser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(chooser), Some(model)) = (&self.chooser, self.chooser_model()) else {
            return;
        };
        let state = chooser.state.read(cx);
        let event = match state.selected_index() {
            Some(index) if !model.busy && index.row < model.rows.len() => {
                ViewEvent::RowActivate(index.row)
            }
            _ => ViewEvent::InputSubmitted(state.query(cx).to_string()),
        };
        self.chooser_event(event, window, cx);
    }

    fn chooser_event(&mut self, event: ViewEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(chooser) = &self.chooser {
            let target = ViewTarget::View(chooser.view.clone());
            self.view_event(&target, event, window, cx);
        }
    }

    /// Runs an offered command whose shortcut is `key`. Called before the
    /// search field sees the key.
    pub(super) fn chooser_key(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.chooser_model() else {
            return;
        };
        let pressed = chord_text(key);
        let command = (model.commands.into_iter())
            .map(|offered| offered.command)
            .find(|command| {
                (self.keymap.chord(Scope::Workbench, command, None))
                    .is_some_and(|chord| chord.to_string() == pressed)
            });
        if let Some(command) = command {
            cx.stop_propagation();
            self.run_chooser_command(&command, window, cx);
        }
    }

    /// Runs `command` and keeps the list open, with the keyboard in its field.
    fn run_chooser_command(
        &mut self,
        command: &CommandId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.execute(command, None, window, cx);
        if let Some(chooser) = &self.chooser {
            (chooser.state).update(cx, |state, cx| state.focus(window, cx));
        }
    }
}

/// One row: its name and what follows it, with the letters that match.
fn chooser_item(
    id: String,
    row: ChooserRow,
    highlighted: bool,
    frame: &SharedFrame,
) -> CommandItem {
    let frame = Rc::clone(frame);
    CommandItem::new()
        .label(format!("{} {}", row.label, row.note))
        .child(move |_, _| {
            div()
                .relative()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .text_size(px(FONT_SIZE))
                .line_height(px(20.))
                .when(row.tone == Tone::Muted, |line| {
                    line.text_color(text_muted())
                })
                .children(row.kind.map(crate::views::row_icon))
                .child(
                    div()
                        .flex_none()
                        .max_w(gpui::relative(0.6))
                        .truncate()
                        .child(marked(&row.label, &row.letters)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(text_muted())
                        .child(marked(&row.note, &row.note_letters)),
                )
                .when(!row.detail.is_empty(), |line| {
                    line.child(
                        div()
                            .flex_none()
                            .max_w(px(200.))
                            .truncate()
                            .text_size(px(12.))
                            .text_color(text_muted())
                            .child(row.detail.clone()),
                    )
                })
                .child(
                    Probe::new(id.clone(), Role::MenuItem, &*row.label)
                        .value(format!("{} {}", row.note, row.detail).trim().to_owned())
                        .selected(highlighted)
                        .element(&frame),
                )
        })
}
