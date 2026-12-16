//! The command palette: every registered command in the component library's
//! command list, inside a modal dialog.
//!
//! The platform lists the commands and matches the typed query, so the list
//! does no filtering of its own. A command that cannot run is drawn muted with
//! its reason but can still be highlighted: the component would move the
//! highlight past a disabled item, and Enter would then run a weaker match
//! than the one typed.
//!
//! Opening the palette changes no platform state, and closing it gives the
//! keyboard back to what had it, so a chosen command runs where the user was.

use super::*;
use gpui::{
    base::actions::Cancel,
    component::{
        IndexPath, WindowExt as _,
        command::{Command, CommandItem, CommandState},
        dialog::DialogEntrance,
    },
};
use retrowork_platform::{PaletteCommand, matching_commands};

/// Name of the palette in `dialog.opened` and `dialog.closed` trace events.
const DIALOG: &str = "palette";

/// What a chosen entry runs once the palette has closed.
type Chosen = (CommandId, Option<Value>);

impl Workbench {
    /// Opens the palette over the window with an empty query and the keyboard
    /// in its search field.
    pub(super) fn show_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // An open menu took the keyboard from what had it before; the
        // palette returns it there.
        if let Some(shown) = self.context_menu.take() {
            (self.platform.shell_mut().trace_mut()).record("context_menu.closed", shown.id);
            self.return_focus = Some(shown.previous);
        }
        if let Some(previous) = self.return_focus.take() {
            previous.focus(window, cx);
        }
        let scope = Scope::focused(window);
        self.dialog_open = true;
        (self.platform.shell_mut().trace_mut()).record("dialog.opened", DIALOG);
        let state = cx.new(|cx| CommandState::new(window, cx));
        let query = state.clone();
        let owner = cx.weak_entity();
        let frame = Rc::clone(&self.frame);
        let automation = self.automation_enabled;
        window.open_dialog(cx, move |dialog, window, cx| {
            let palette = owner.update(cx, |this, cx| {
                this.render_palette(&state, scope, window, cx)
            });
            let dismissed = owner.clone();
            dialog
                .w(px(680.))
                // Keeps the content, and the test frame marker in its corner,
                // clear of the dialog's rounded border.
                .p_2()
                .margin_top(px(48.))
                .entrance(DialogEntrance::None)
                .close_button(false)
                .children(palette.ok())
                .when(automation, |dialog| {
                    dialog.child(crate::semantics::frame_marker(&frame))
                })
                .on_ok(|_, _, _| false)
                // A click outside the palette.
                .on_cancel(move |_, window, cx| {
                    let _ = dismissed.update(cx, |this, cx| this.close_palette(None, window, cx));
                    false
                })
        });
        query.update(cx, |state, cx| state.focus(window, cx));
    }

    /// The search field, the matching commands and the count, as the current
    /// query and availability give them.
    fn render_palette(
        &mut self,
        state: &Entity<CommandState>,
        scope: Scope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let commands = self.keymap.palette_commands(scope, &self.platform);
        let total = commands.len();
        let query = state.read(cx).query(cx);
        let rows: Rc<Vec<PaletteCommand>> = Rc::new(
            matching_commands(&commands, &query)
                .into_iter()
                .map(|index| commands[index].clone())
                .collect(),
        );
        // The list keeps its highlighted row while that row exists and
        // otherwise highlights the first.
        let highlighted = (state.read(cx).selected_index())
            .map(|index| index.row)
            .filter(|row| *row < rows.len())
            .unwrap_or(0);
        let items = rows.iter().enumerate().map(|(row, command)| {
            palette_item(command.clone(), row == highlighted, Rc::clone(&self.frame))
        });
        let count = format!("{} of {total} commands", rows.len());
        let (empty_frame, count_frame) = (Rc::clone(&self.frame), Rc::clone(&self.frame));
        let owner = cx.weak_entity();
        let confirmed = Rc::clone(&rows);
        let search = state.clone();
        let list = Command::new(state)
            .items(items)
            .filterable(false)
            .bordered(false)
            .max_h(px(360.))
            .placeholder("Type a command name")
            .empty(move |_, _, _| {
                let text = "No matching command";
                div()
                    .relative()
                    .py_4()
                    .px_3()
                    .text_color(text_muted())
                    .child(text)
                    .child(Probe::new("palette.empty", Role::Text, text).element(&empty_frame))
            })
            .footer(move |_, _, _| {
                div()
                    .relative()
                    .flex()
                    .justify_between()
                    .px_3()
                    .py_1()
                    .border_t_1()
                    .border_color(border())
                    .text_color(text_muted())
                    .child(count.clone())
                    .child("↑↓ select · Enter run · Esc close")
                    .child(
                        Probe::new("palette.count", Role::Text, count.clone())
                            .element(&count_frame),
                    )
            })
            .on_confirm(move |index: IndexPath, window, cx| {
                let Some(command) = confirmed.get(index.row) else {
                    return;
                };
                let ran = owner.update(cx, |this, cx| this.choose_command(command, window, cx));
                if ran.is_ok_and(|ran| !ran) {
                    // A click on the row took the keyboard from the search
                    // field.
                    search.update(cx, |state, cx| state.focus(window, cx));
                }
            });
        let focused = state.focus_handle(cx).is_focused(window);
        div()
            .relative()
            .w_full()
            // Escape closes at once; the list alone would first only clear
            // the query.
            .capture_action(cx.listener(|this, _: &Cancel, window, cx| {
                cx.stop_propagation();
                this.close_palette(None, window, cx);
            }))
            .child(list)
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
            )
            .into_any_element()
    }

    /// Runs a chosen entry after closing the palette, or says why it cannot
    /// run and stays open. Returns whether the entry will run.
    fn choose_command(
        &mut self,
        command: &PaletteCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let control = format!("palette.item.{}", command.id);
        let args = command.args.as_ref();
        // Background work may have changed availability since the row was drawn.
        let reason = (self.platform)
            .command_disabled_reason(&command.command, args)
            .or_else(|| command.disabled.clone());
        if let Some(reason) = reason {
            let shell = self.platform.shell_mut();
            shell.trace_mut().record("palette.refused", &control);
            shell.set_status(format!("{} cannot run: {reason}", command.path));
            cx.notify();
            return false;
        }
        self.activated(&control);
        let chosen = (command.command.clone(), command.args.clone());
        self.close_palette(Some(chosen), window, cx);
        true
    }

    /// Closes the palette, which returns the keyboard to what had it, and
    /// then runs the chosen command, if any.
    fn close_palette(
        &mut self,
        chosen: Option<Chosen>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.close_dialog(cx);
        (self.platform.shell_mut().trace_mut()).record("dialog.closed", DIALOG);
        let Some((command, args)) = chosen else {
            // Key dispatch can redraw before the next-frame callback runs.
            // The restored focus can accept shortcuts as soon as the dialog closes.
            self.dialog_open = false;
            self.after_change(window, cx);
            return;
        };
        let owner = cx.weak_entity();
        // The command runs once a frame without the palette has been laid
        // out, so that focus and editor actions find their targets.
        window.on_next_frame(move |window, cx| {
            let _ = owner.update(cx, |this, cx| {
                this.dialog_open = false;
                this.execute(&command, args.as_ref(), window, cx);
            });
        });
        cx.notify();
    }
}

/// One row: where the command is found, why it cannot run, and its shortcut,
/// observed as `palette.item.<entry id>`.
fn palette_item(command: PaletteCommand, highlighted: bool, frame: SharedFrame) -> CommandItem {
    let label = command.path.clone();
    CommandItem::new().label(label).child(move |_, _| {
        let id = format!("palette.item.{}", command.id);
        let chord = (command.chord.as_ref()).map_or_else(String::new, |chord| chord.display());
        div()
            .relative()
            .w_full()
            .flex()
            .items_center()
            .gap_3()
            .when(command.disabled.is_some(), |row| {
                row.text_color(text_muted())
            })
            // A long path, such as a recent project's, wraps: its end is
            // what tells it apart.
            .child(div().flex_1().min_w_0().child(command.path.clone()))
            .children(command.disabled.clone().map(|reason| {
                div()
                    .max_w(px(300.))
                    .truncate()
                    .text_xs()
                    .italic()
                    .text_color(text_muted())
                    .child(reason)
            }))
            .child(
                div()
                    .flex_none()
                    .text_color(text_muted())
                    .child(chord.clone()),
            )
            .child(
                Probe::new(id, Role::MenuItem, command.path.clone())
                    .value(chord)
                    .selected(highlighted)
                    .disabled_reason(command.disabled.clone())
                    .element(&frame),
            )
    })
}
