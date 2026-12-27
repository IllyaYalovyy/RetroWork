//! The command palette: every registered command in the component library's
//! command list, inside a modal dialog.
//!
//! The platform lists the commands and matches the typed query, so the list
//! does no filtering of its own. A command that cannot run is drawn muted with
//! its reason but can still be highlighted: the component would move the
//! highlight past a disabled item, and Enter would then run a weaker match
//! than the one typed.
//!
//! Without a query the commands the user pinned come first, then the ones they
//! ran last. The highlighted entry can be pinned, hidden and given another
//! shortcut, and put on the toolbar as a button. Hidden entries are listed on
//! their own, to show them again.
//!
//! Another command can ask for one of the entries. It then runs with the chosen
//! one as its argument, and the palette only chooses.
//!
//! Opening the palette changes no platform state, and closing it gives the
//! keyboard back to what had it, so a chosen command runs where the user was.

use super::*;
use gpui::{
    SharedString, WeakEntity,
    base::actions::Cancel,
    component::{
        IndexPath, WindowExt as _,
        command::{Command, CommandGroup, CommandItem, CommandState},
        dialog::DialogEntrance,
        kbd::Kbd,
    },
};
use retrowork_platform::{PaletteCommand, buttons::COMMAND_ADD_BUTTON, matching_commands};

/// Name of the palette in `dialog.opened` and `dialog.closed` trace events.
const DIALOG: &str = "palette";

/// The palette while it is open.
pub(super) struct OpenPalette {
    state: Entity<CommandState>,
    /// Decides which shortcuts the entries show.
    scope: Scope,
    /// Whether it lists the entries the user hid instead of the others.
    hidden: bool,
    /// The command that asked for an entry, with its other arguments.
    asker: Option<(CommandId, Value)>,
    /// The entries drawn last, by group.
    groups: Rc<Vec<Group>>,
}

/// Entries under one heading. The matches of a query have none.
struct Group {
    heading: Option<&'static str>,
    rows: Vec<Row>,
}

/// One entry as it is drawn.
#[derive(Clone)]
struct Row {
    command: PaletteCommand,
    /// The characters of its name that the query matches.
    letters: Vec<usize>,
    pinned: bool,
    hidden: bool,
}

/// What happens once the palette has closed.
enum Next {
    /// The user goes on where they were.
    Nothing,
    Run(CommandId, Option<Value>),
    /// The dialog that changes the shortcut of this command opens.
    ChangeShortcut(CommandId, Option<Value>),
}

impl Workbench {
    /// Opens the palette over the window with an empty query and the keyboard
    /// in its search field. The chosen command goes to the `asker`, if there is
    /// one, instead of running.
    pub(super) fn show_palette(
        &mut self,
        asker: Option<(CommandId, Value)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_menus(window, cx);
        let scope = Scope::focused(window);
        let state = self.open_list(
            DIALOG,
            Self::render_palette,
            |this, window, cx| this.close_palette(Next::Nothing, window, cx),
            window,
            cx,
        );
        self.palette = Some(OpenPalette {
            state,
            scope,
            hidden: false,
            asker,
            groups: Rc::default(),
        });
    }

    /// Opens a list below a search field over the window and gives the field
    /// the keyboard. `render` draws both, and `dismiss` closes them after a
    /// click outside.
    pub(super) fn open_list(
        &mut self,
        name: &str,
        render: fn(&mut Self, &mut Window, &mut Context<Self>) -> Option<AnyElement>,
        dismiss: fn(&mut Self, &mut Window, &mut Context<Self>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<CommandState> {
        self.dialog_open = true;
        (self.platform.shell_mut().trace_mut()).record("dialog.opened", name);
        let state = cx.new(|cx| CommandState::new(window, cx));
        let owner = cx.weak_entity();
        let frame = Rc::clone(&self.frame);
        let automation = self.automation_enabled;
        let choices = Rc::clone(&self.palette_choices);
        window.open_dialog(cx, move |dialog, window, cx| {
            let list = owner.update(cx, |this, cx| render(this, window, cx));
            let dismissed = owner.clone();
            let (width, _, top) = choices.bounds(window.viewport_size().height);
            dialog
                .w(width)
                // Keeps the content, and the test frame marker in its corner,
                // clear of the dialog's rounded border.
                .p_2()
                .margin_top(top)
                .entrance(DialogEntrance::None)
                .close_button(false)
                .children(list.ok().flatten())
                .when(automation, |dialog| {
                    dialog.child(crate::semantics::frame_marker(&frame))
                })
                .on_ok(|_, _, _| false)
                // A click outside.
                .on_cancel(move |_, window, cx| {
                    let _ = dismissed.update(cx, |this, cx| dismiss(this, window, cx));
                    false
                })
        });
        state.update(cx, |state, cx| state.focus(window, cx));
        state
    }

    /// The entries the palette lists for `query`, how many there are without
    /// one, and how many the user hid.
    fn palette_groups(&self, palette: &OpenPalette, query: &str) -> (Vec<Group>, usize, usize) {
        let choices = &self.palette_choices;
        let mut commands = self.keymap.palette_commands(palette.scope, &self.platform);
        let all = commands.len();
        commands.retain(|command| choices.hidden.contains(command) == palette.hidden);
        let hidden = if palette.hidden {
            commands.len()
        } else {
            all - commands.len()
        };
        if !choices.shows_unavailable() && palette.asker.is_none() {
            commands.retain(|command| command.disabled.is_none());
        }
        let row = |index: usize, letters| {
            let command: &PaletteCommand = &commands[index];
            Row {
                command: command.clone(),
                letters,
                pinned: choices.pinned.contains(command),
                hidden: palette.hidden,
            }
        };
        let [pinned, recent] = choices.first(&commands);
        let groups = if query.trim().is_empty() && palette.hidden {
            vec![Group {
                heading: Some("Hidden"),
                rows: (0..commands.len())
                    .map(|index| row(index, Vec::new()))
                    .collect(),
            }]
        } else if query.trim().is_empty() {
            let rest = (0..commands.len())
                .filter(|index| !pinned.contains(index) && !recent.contains(index));
            let (ready, waiting): (Vec<_>, Vec<_>) =
                rest.partition(|index| commands[*index].disabled.is_none());
            [
                ("Pinned", pinned),
                ("Used last", recent),
                ("Commands", ready),
                ("Not available now", waiting),
            ]
            .map(|(heading, indices)| Group {
                heading: Some(heading),
                rows: (indices.into_iter())
                    .map(|index| row(index, Vec::new()))
                    .collect(),
            })
            .into()
        } else {
            let first: Vec<_> = (pinned.iter().chain(&recent))
                .map(|index| commands[*index].id.clone())
                .collect();
            let matches = matching_commands(&commands, query, &first);
            vec![Group {
                heading: None,
                rows: (matches.into_iter())
                    .map(|found| row(found.index, found.letters))
                    .collect(),
            }]
        };
        (groups, commands.len(), hidden)
    }

    /// The search field, the matching commands and the count, as the current
    /// query and availability give them.
    fn render_palette(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let palette = self.palette.as_ref()?;
        let (state, asked) = (palette.state.clone(), palette.asker.is_some());
        let query = state.read(cx).query(cx);
        let (groups, total, hidden) = self.palette_groups(palette, &query);
        let groups = Rc::new(groups);
        self.palette.as_mut()?.groups = Rc::clone(&groups);
        // The list keeps its highlighted row while that row exists and
        // otherwise highlights the first.
        let highlighted = (state.read(cx).selected_index())
            .filter(|index| row_at(&groups, *index).is_some())
            .or_else(|| {
                let first = groups.iter().position(|group| !group.rows.is_empty())?;
                Some(IndexPath::new(0).section(first))
            });
        let owner = cx.weak_entity();
        let listed = groups.iter().enumerate().map(|(section, group)| {
            let items = group.rows.iter().enumerate().map(|(index, row)| {
                let highlighted = highlighted == Some(IndexPath::new(index).section(section));
                self.palette_item(row.clone(), highlighted, highlighted && !asked, &owner)
            });
            let list = CommandGroup::new().items(items);
            match group.heading {
                Some(heading) => list.label(heading),
                None => list,
            }
        });
        let shown: usize = groups.iter().map(|group| group.rows.len()).sum();
        let count = format!("{shown} of {total} commands");
        let empty_frame = Rc::clone(&self.frame);
        let list = listed
            .fold(Command::new(&state), Command::group)
            .filterable(false)
            .bordered(false)
            .max_h(self.palette_choices.bounds(window.viewport_size().height).1)
            .placeholder(if asked {
                "Choose a command for the toolbar"
            } else {
                "Type a command name"
            })
            .empty(move |_, _, _| {
                let text = "No matching command";
                div()
                    .relative()
                    .py_4()
                    .px_3()
                    .text_size(px(FONT_SIZE))
                    .text_color(text_muted())
                    .child(text)
                    .child(Probe::new("palette.empty", Role::Text, text).element(&empty_frame))
            })
            .on_confirm({
                let owner = owner.clone();
                move |index: IndexPath, window, cx| {
                    let _ = owner.update(cx, |this, cx| this.choose_command(index, window, cx));
                }
            });
        let focused = state.focus_handle(cx).is_focused(window);
        let palette = div()
            .relative()
            .w_full()
            // Escape closes at once; the list alone would first only clear
            // the query.
            .capture_action(cx.listener(|this, _: &Cancel, window, cx| {
                cx.stop_propagation();
                this.close_palette(Next::Nothing, window, cx);
            }))
            .child(list)
            .child(self.palette_footer(count, hidden, cx))
            // The search field is the list's first row.
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(32.))
                    .child(
                        Probe::new("palette.query", Role::TextField, "Command name")
                            .value(query.to_string())
                            .focused(focused)
                            .element(&self.frame),
                    ),
            );
        Some(palette.into_any_element())
    }

    /// How many commands match, the way to the `hidden` ones, and the keys that
    /// act on the highlighted one.
    fn palette_footer(
        &self,
        count: String,
        hidden: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let palette = self.palette.as_ref();
        let listing = palette.is_some_and(|palette| palette.hidden);
        let asked = palette.is_some_and(|palette| palette.asker.is_some());
        let hint = |key: &str, does: &'static str| {
            (div().flex().items_center().gap_1())
                .child(Kbd::label(key_text(key)))
                .child(does)
        };
        let toggle = (hidden > 0 || listing).then(|| {
            let label = if listing {
                "Back to the others".to_owned()
            } else {
                format!("{hidden} hidden")
            };
            let button = Button::new("palette.hidden")
                .ghost()
                .xsmall()
                .label(label.clone())
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(palette) = &mut this.palette {
                        palette.hidden = !palette.hidden;
                    }
                    this.activated("palette.hidden");
                    this.focus_palette(window, cx);
                    cx.notify();
                }));
            (div().relative().child(button))
                .child(Probe::new("palette.hidden", Role::Button, label).element(&self.frame))
        });
        div()
            .relative()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .pt_1()
            .border_t_1()
            .border_color(border())
            .text_size(px(12.))
            .text_color(text_muted())
            .child(
                (div().relative().child(count.clone()))
                    .child(Probe::new("palette.count", Role::Text, count).element(&self.frame)),
            )
            .children(toggle)
            .child(div().flex_1())
            .map(|footer| {
                if asked {
                    return footer.child(hint("enter", "Add"));
                }
                footer
                    .child(hint("enter", "Run"))
                    .child(hint(PIN_KEY, "Pin"))
                    .child(hint(HIDE_KEY, if listing { "Show" } else { "Hide" }))
                    .child(hint(BUTTON_KEY, "To the toolbar"))
                    .child(hint(CHANGE_KEY, "Change shortcut"))
            })
    }

    /// One row: the name with the letters the query matches, why the command
    /// cannot run, where it is found and its shortcut, observed as
    /// `palette.item.<entry id>`. With `acts` it also has the buttons that act on
    /// it.
    fn palette_item(
        &self,
        row: Row,
        highlighted: bool,
        acts: bool,
        owner: &WeakEntity<Self>,
    ) -> CommandItem {
        let frame = Rc::clone(&self.frame);
        let owner = owner.clone();
        CommandItem::new()
            .label(row.command.path())
            .child(move |_, _| {
                let command = &row.command;
                let chord = command.chord.as_ref().map(KeyChord::display);
                let buttons = [
                    RowButton {
                        id: "palette.pin",
                        icon: if row.pinned { "pin-off" } else { "pin" },
                        does: if row.pinned {
                            "Unpin"
                        } else {
                            "Pin to the top"
                        },
                        key: PIN_KEY,
                        run: Self::pin_command,
                    },
                    RowButton {
                        id: "palette.hide",
                        icon: if row.hidden { "eye" } else { "eye-off" },
                        does: if row.hidden { "Show again" } else { "Hide" },
                        key: HIDE_KEY,
                        run: Self::hide_command,
                    },
                    RowButton {
                        id: "palette.button",
                        icon: "square-plus",
                        does: "Add to the toolbar",
                        key: BUTTON_KEY,
                        run: Self::add_to_toolbar,
                    },
                    RowButton {
                        id: "palette.shortcut",
                        icon: "keyboard",
                        does: "Change the shortcut",
                        key: CHANGE_KEY,
                        run: Self::change_highlighted_shortcut,
                    },
                ];
                div()
                    .relative()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_3()
                    .text_size(px(FONT_SIZE))
                    .line_height(px(20.))
                    .when(command.disabled.is_some(), |row| {
                        row.text_color(text_muted())
                    })
                    // A long name, such as a recent project's, wraps: its end
                    // is what tells it apart.
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(marked(&command.name, &row.letters)),
                    )
                    .children(command.disabled.clone().map(|reason| {
                        div()
                            .max_w(px(280.))
                            .truncate()
                            .text_size(px(12.))
                            .italic()
                            .child(reason)
                    }))
                    .when(acts, |line| {
                        line.child(
                            (div().flex().flex_none().my(px(-2.)))
                                .children(buttons.map(|button| button.render(&owner, &frame))),
                        )
                    })
                    .when(row.pinned && !highlighted, |line| {
                        line.children(
                            render::icon_named("pin")
                                .map(|icon| Icon::new(icon).size(px(12.)).text_color(text_muted())),
                        )
                    })
                    .child(
                        div()
                            .flex_none()
                            .max_w(px(180.))
                            .truncate()
                            .text_size(px(12.))
                            .text_color(text_muted())
                            .child(command.place.clone()),
                    )
                    .children(chord.clone().map(|chord| Kbd::label(chord).flex_none()))
                    .child(
                        Probe::new(
                            format!("palette.item.{}", command.id),
                            Role::MenuItem,
                            command.path(),
                        )
                        .value(chord.unwrap_or_default())
                        .selected(highlighted)
                        .disabled_reason(command.disabled.clone())
                        .element(&frame),
                    )
            })
    }

    /// Handles the keys that act on the highlighted entry of the open palette.
    /// Called before the search field sees them.
    pub(super) fn palette_key(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if (self.palette.as_ref()).is_none_or(|palette| palette.asker.is_some()) {
            return;
        }
        match chord_text(key).as_str() {
            CHANGE_KEY => self.change_highlighted_shortcut(window, cx),
            BUTTON_KEY => self.add_to_toolbar(window, cx),
            PIN_KEY => self.pin_command(window, cx),
            HIDE_KEY => self.hide_command(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The entry the palette highlights.
    fn highlighted_command(&self, cx: &App) -> Option<&PaletteCommand> {
        let palette = self.palette.as_ref()?;
        let index = palette.state.read(cx).selected_index()?;
        row_at(&palette.groups, index).map(|row| &row.command)
    }

    /// Pins the highlighted command, or unpins it, and stays open.
    fn pin_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(command) = self.highlighted_command(cx).cloned() {
            let pinned = self.palette_choices.pinned.toggle(&command);
            let outcome = if pinned { "Pinned" } else { "Unpinned" };
            self.palette_changed(outcome, &command, window, cx);
        }
    }

    /// Leaves the highlighted command out of the palette, or shows it again.
    fn hide_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(command) = self.highlighted_command(cx).cloned() {
            let hidden = self.palette_choices.hidden.toggle(&command);
            let outcome = if hidden { "Hid" } else { "Shows again:" };
            self.palette_changed(outcome, &command, window, cx);
        }
    }

    /// Reports what was done with `command` and keeps the palette open.
    fn palette_changed(
        &mut self,
        outcome: &str,
        command: &PaletteCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shell = self.platform.shell_mut();
        (shell.trace_mut()).record("palette.changed", format!("{outcome} {}", command.id));
        shell.set_status(format!("{outcome} {}", command.path()));
        self.focus_palette(window, cx);
        self.after_change(window, cx);
    }

    /// Puts a button for the highlighted command on the toolbar, and stays open.
    fn add_to_toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(command) = self.highlighted_command(cx).cloned() else {
            return;
        };
        if self.lacks_arguments(&command) {
            self.refuse_command(&command, window, cx);
            return;
        }
        // A failure is already reported in Output, status and trace.
        let add = CommandId::literal(COMMAND_ADD_BUTTON);
        let _ = (self.platform).execute(&add, Some(&with_chosen(Value::Null, command)));
        self.focus_palette(window, cx);
        self.after_change(window, cx);
    }

    /// Closes the palette and asks for another shortcut of the highlighted
    /// command.
    fn change_highlighted_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(command) = self.highlighted_command(cx).cloned() else {
            return;
        };
        let next = Next::ChangeShortcut(command.command, command.args);
        self.close_palette(next, window, cx);
    }

    /// Gives the keyboard back to the search field after a click in the list.
    fn focus_palette(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(palette) = &self.palette {
            (palette.state).update(cx, |state, cx| state.focus(window, cx));
        }
    }

    /// Whether `command` can never run as it is listed.
    fn lacks_arguments(&self, command: &PaletteCommand) -> bool {
        let contributions = self.platform.contributions();
        command.args.is_none() && contributions.requires_arguments(&command.command)
    }

    /// Says why `command` cannot be chosen, and keeps the palette open.
    fn refuse_command(
        &mut self,
        command: &PaletteCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reason = command.disabled.as_deref().unwrap_or_default();
        let shell = self.platform.shell_mut();
        (shell.trace_mut()).record("palette.refused", format!("palette.item.{}", command.id));
        shell.set_status(format!("{} cannot run: {reason}", command.path()));
        self.focus_palette(window, cx);
        cx.notify();
    }

    /// Runs the entry at `index` after closing the palette, or gives it to the
    /// command that asked for one. Says why it cannot run and stays open
    /// otherwise.
    fn choose_command(&mut self, index: IndexPath, window: &mut Window, cx: &mut Context<Self>) {
        let Some(palette) = &self.palette else {
            return;
        };
        let asker = palette.asker.clone();
        let Some(mut command) = (row_at(&palette.groups, index)).map(|row| row.command.clone())
        else {
            return;
        };
        let refused = match asker {
            // It need not be possible now, but some time.
            Some(_) => self.lacks_arguments(&command),
            None => {
                // Background work may have changed availability since the row
                // was drawn.
                command.disabled = (self.platform)
                    .command_disabled_reason(&command.command, command.args.as_ref())
                    .or(command.disabled);
                command.disabled.is_some()
            }
        };
        if refused {
            self.refuse_command(&command, window, cx);
            return;
        }
        self.activated(&format!("palette.item.{}", command.id));
        if let Some((asker, args)) = asker {
            let next = Next::Run(asker, Some(with_chosen(args, command)));
            self.close_palette(next, window, cx);
            return;
        }
        self.palette_choices.ran(&command);
        self.close_palette(Next::Run(command.command, command.args), window, cx);
    }

    /// Closes the palette, which returns the keyboard to what had it, and
    /// then does what comes next.
    fn close_palette(&mut self, next: Next, window: &mut Window, cx: &mut Context<Self>) {
        self.palette = None;
        window.close_dialog(cx);
        (self.platform.shell_mut().trace_mut()).record("dialog.closed", DIALOG);
        if matches!(next, Next::Nothing) {
            // Key dispatch can redraw before the next-frame callback runs.
            // The restored focus can accept shortcuts as soon as the dialog closes.
            self.dialog_open = false;
            self.after_change(window, cx);
            return;
        }
        let owner = cx.weak_entity();
        // The command runs once a frame without the palette has been laid
        // out, so that focus and editor actions find their targets.
        window.on_next_frame(move |window, cx| {
            let _ = owner.update(cx, |this, cx| {
                this.dialog_open = false;
                match next {
                    Next::Nothing => {}
                    Next::Run(command, args) => {
                        this.execute(&command, args.as_ref(), window, cx);
                    }
                    Next::ChangeShortcut(command, args) => {
                        this.show_shortcut_dialog(&command, args.as_ref(), window, cx);
                    }
                }
            });
        });
        cx.notify();
    }
}

/// Changes the shortcut of the highlighted entry.
const CHANGE_KEY: &str = "alt-enter";
/// Pins the highlighted entry, or unpins it.
const PIN_KEY: &str = "alt-p";
/// Hides the highlighted entry, or shows it again.
const HIDE_KEY: &str = "alt-h";
/// Puts a button for the highlighted entry on the toolbar.
const BUTTON_KEY: &str = "alt-t";

/// The arguments `args` of a command that asked for another one, with the
/// `chosen` one.
fn with_chosen(mut args: Value, chosen: PaletteCommand) -> Value {
    args["command"] = chosen.command.as_str().into();
    args["title"] = chosen.name.into();
    if let Some(given) = chosen.args {
        args["args"] = given;
    }
    args
}

/// The entry at `index` of the list.
fn row_at(groups: &[Group], index: IndexPath) -> Option<&Row> {
    groups.get(index.section)?.rows.get(index.row)
}

/// `name` with the characters at `letters` standing out.
pub(super) fn marked(name: &str, letters: &[usize]) -> gpui::StyledText {
    let style = gpui::HighlightStyle {
        color: Some(matched().into()),
        font_weight: Some(gpui::FontWeight::BOLD),
        ..Default::default()
    };
    let ranges: Vec<_> = (name.char_indices().enumerate())
        .filter(|(position, _)| letters.binary_search(position).is_ok())
        .map(|(_, (start, letter))| (start..start + letter.len_utf8(), style))
        .collect();
    gpui::StyledText::new(name.to_owned()).with_highlights(ranges)
}

/// How a shortcut of the palette is shown.
pub(super) fn key_text(key: &str) -> String {
    KeyChord::outside_text(key).map_or_else(|_| key.to_owned(), |key| key.display())
}

/// A small button of the highlighted row.
struct RowButton {
    id: &'static str,
    icon: &'static str,
    does: &'static str,
    key: &'static str,
    run: fn(&mut Workbench, &mut Window, &mut Context<Workbench>),
}

impl RowButton {
    /// Draws it. A click does not reach the row, which would run the command.
    fn render(self, owner: &WeakEntity<Workbench>, frame: &SharedFrame) -> gpui::Div {
        let owner = owner.clone();
        let run = self.run;
        let button = Button::new(self.id)
            .ghost()
            .xsmall()
            .children(render::icon_named(self.icon).map(Icon::new))
            .tooltip(SharedString::from(format!(
                "{} ({})",
                self.does,
                key_text(self.key)
            )))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                let _ = owner.update(cx, |this, cx| run(this, window, cx));
            });
        (div().relative().child(button))
            .child(Probe::new(self.id, Role::Button, self.does).element(frame))
    }
}
