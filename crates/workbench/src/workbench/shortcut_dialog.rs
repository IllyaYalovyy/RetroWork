//! The dialog that changes the shortcut of a command. The user presses the new
//! keys, sees what they run until now, and saves them to the keymap file.

use super::*;
use crate::keymap::Change;
use gpui::{
    KeyContext,
    component::{
        Disableable as _,
        button::{Button, ButtonVariants as _},
        dialog::{DialogEntrance, DialogFooter},
        kbd::Kbd,
    },
};
use retrowork_platform::PaletteCommand;

/// Name of the dialog in `dialog.opened` and `dialog.closed` trace events.
const DIALOG: &str = "shortcut";

/// The dialog while it is open.
pub(super) struct ShortcutDialog {
    command: PaletteCommand,
    /// The keys pressed last, or why they cannot be a shortcut.
    pressed: Option<Result<Pressed, String>>,
    /// Why the keymap file could not be changed.
    failure: Option<String>,
    /// Has the keyboard while the dialog waits for keys.
    keys: FocusHandle,
}

/// Keys that can be a shortcut.
struct Pressed {
    chord: KeyChord,
    /// What they do while text is edited, in words, such as `copy`.
    edits: Option<String>,
}

impl Workbench {
    /// Asks for another shortcut of `command` with `args`.
    pub(super) fn show_shortcut_dialog(
        &mut self,
        command: &CommandId,
        args: Option<&Value>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(command) = (self.platform.palette_commands().into_iter())
            .find(|entry| &entry.command == command && entry.args.as_ref() == args)
        else {
            return;
        };
        let keys = cx.focus_handle();
        (self.platform.shell_mut().trace_mut())
            .record("dialog.opened", format!("{DIALOG} {}", command.id));
        self.dialog_open = true;
        self.shortcut_dialog = Some(ShortcutDialog {
            command,
            pressed: None,
            failure: None,
            keys: keys.clone(),
        });
        let owner = cx.weak_entity();
        let frame = Rc::clone(&self.frame);
        let automation = self.automation_enabled;
        window.open_dialog(cx, move |dialog, window, cx| {
            let parts = owner.update(cx, |this, cx| this.render_shortcut_dialog(window, cx));
            let dismissed = owner.clone();
            let dialog = dialog
                .w(px(460.))
                .entrance(DialogEntrance::None)
                .close_button(false)
                .overlay_closable(false)
                .when(automation, |dialog| {
                    dialog.child(crate::semantics::frame_marker(&frame))
                })
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, window, cx| {
                    let _ = dismissed.update(cx, |this, cx| this.finish_shortcut(window, cx));
                    false
                });
            match parts.ok().flatten() {
                Some((content, footer)) => dialog.child(content).footer(footer),
                None => dialog,
            }
        });
        keys.focus(window, cx);
        cx.notify();
    }

    /// The keys and what they mean, and the buttons.
    fn render_shortcut_dialog(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(AnyElement, DialogFooter)> {
        let dialog = self.shortcut_dialog.as_ref()?;
        let command = &dialog.command;
        let row = self.keymap.row(&command.command, command.args.as_ref());
        let current: Vec<_> = (row
            .iter()
            .flat_map(|row| row.keys.iter().flatten().cloned()))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
        let focused = dialog.keys.is_focused(window);
        let shown = match &dialog.pressed {
            Some(Ok(pressed)) => vec![pressed.chord.display()],
            _ => current.iter().map(KeyChord::display).collect(),
        };
        let hint = match (&dialog.pressed, shown.is_empty()) {
            (Some(Ok(_)), _) => "Enter saves",
            (_, true) => "No shortcut. Press the new keys",
            (_, false) => "Press the new keys",
        };
        let (message, tone) = self.shortcut_message(dialog);
        let field = div()
            .id("shortcut-keys")
            .relative()
            .track_focus(&dialog.keys)
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .h(px(84.))
            .rounded(px(4.))
            .border_1()
            .border_color(if focused { accent() } else { border() })
            .bg(surface())
            .child((div().flex().gap_2()).children((shown.iter()).map(|keys| {
                // The shortcut that would be replaced is not the news.
                let new = matches!(dialog.pressed, Some(Ok(_)));
                Kbd::label(keys.clone())
                    .px_2()
                    .py_1()
                    .text_size(px(16.))
                    .when(new, |keys| keys.text_color(text()))
            })))
            .child(div().text_color(text_muted()).child(hint))
            .child(
                Probe::new("shortcut.keys", Role::TextField, hint)
                    .value(shown.join(", "))
                    .focused(focused)
                    .element(&self.frame),
            );
        let content = div()
            .flex()
            .flex_col()
            .gap_2()
            .text_size(px(FONT_SIZE))
            .line_height(px(20.))
            .child(
                (div().relative())
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(format!("Shortcut of {}", command.path()))
                    .child(
                        Probe::new("shortcut.command", Role::Text, command.path())
                            .element(&self.frame),
                    ),
            )
            .child(field)
            // Keeps the room of two lines, so that the buttons stay in place.
            .child(
                (div().relative().min_h(px(40.)))
                    .text_color(theme::tone(tone))
                    .child(message.clone())
                    .child(
                        Probe::new("shortcut.message", Role::Text, message).element(&self.frame),
                    ),
            )
            .into_any_element();

        let by_user = row.is_some_and(|row| row.by_user.contains(&true));
        let default = (self.platform.contributions().key_bindings().iter())
            .find(|binding| binding.command == command.command && binding.args == command.args)
            .map_or("no shortcut".to_owned(), |binding| binding.chord.display());
        let ready = matches!(dialog.pressed, Some(Ok(_)));
        let button = |id: &'static str, label: String, enabled: bool| {
            let frame = Rc::clone(&self.frame);
            let button = Button::new(id)
                .small()
                .label(label.clone())
                .disabled(!enabled);
            let click = cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.activated(id);
                match id {
                    "shortcut.save" => this.save_shortcut(window, cx),
                    "shortcut.default" => this.change_shortcut(Change::Reset, window, cx),
                    "shortcut.remove" => this.change_shortcut(Change::Remove, window, cx),
                    _ => this.finish_shortcut(window, cx),
                }
            });
            let button = if id == "shortcut.save" {
                button.primary()
            } else {
                button
            };
            div()
                .relative()
                .child(button.on_click(click))
                .child(Probe::new(id, Role::Button, label).element(&frame))
        };
        let footer = DialogFooter::new()
            .children(by_user.then(|| button("shortcut.default", format!("Use {default}"), true)))
            .children(
                (!current.is_empty()).then(|| button("shortcut.remove", "Remove".into(), true)),
            )
            .child(div().flex_1())
            .child(button("shortcut.cancel", "Cancel".into(), true))
            .child(button("shortcut.save", "Save".into(), ready));
        Some((content, footer))
    }

    /// What the user should know about the keys they pressed.
    fn shortcut_message(&self, dialog: &ShortcutDialog) -> (String, Tone) {
        if let Some(failure) = &dialog.failure {
            return (failure.clone(), Tone::Error);
        }
        let Pressed { chord, edits } = match &dialog.pressed {
            None => return (String::new(), Tone::Muted),
            Some(Err(reason)) => return (reason.clone(), Tone::Warning),
            Some(Ok(pressed)) => pressed,
        };
        let command = &dialog.command;
        let others: Vec<_> = (self.keymap.runs(chord).into_iter())
            .filter(|entry| entry.command != command.command || entry.args != command.args)
            .map(|entry| entry.name)
            .collect();
        if !others.is_empty() {
            let message = format!(
                "{} runs {} now. It will run {} instead.",
                chord.display(),
                others.join(" and "),
                command.name
            );
            return (message, Tone::Warning);
        }
        match edits {
            Some(action) => {
                let message = format!(
                    "Text fields use {} to {action}. In the editor it will run {} instead.",
                    chord.display(),
                    command.name
                );
                (message, Tone::Warning)
            }
            None => (format!("{} is free", chord.display()), Tone::Muted),
        }
    }

    /// Takes the keys pressed while the dialog waits for them, before they can
    /// run anything. Escape and Tab keep what they do in every dialog.
    pub(super) fn shortcut_key(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) =
            (self.shortcut_dialog.as_mut()).filter(|dialog| dialog.keys.is_focused(window))
        else {
            return;
        };
        let keys = chord_text(key);
        match keys.as_str() {
            "escape" | "tab" | "shift-tab" => return,
            "enter" => self.save_shortcut(window, cx),
            _ => {
                let pressed = KeyChord::parse(&keys).map(|chord| Pressed {
                    chord,
                    edits: editing_action(key, cx),
                });
                dialog.pressed = Some(pressed.map_err(|error| error.to_string()));
                dialog.failure = None;
            }
        }
        cx.stop_propagation();
        cx.notify();
        window.refresh();
    }

    /// Saves the keys pressed last, if they can be a shortcut.
    fn save_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pressed = (self.shortcut_dialog.as_ref()).and_then(|dialog| dialog.pressed.as_ref());
        if let Some(Ok(pressed)) = pressed {
            let chord = pressed.chord.clone();
            self.change_shortcut(Change::Assign(chord), window, cx);
        }
    }

    /// Writes the change to the keymap file and closes the dialog, or says in
    /// it why that failed.
    fn change_shortcut(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.shortcut_dialog else {
            return;
        };
        let command = &dialog.command;
        let outcome = match &change {
            Change::Assign(chord) => format!("{} runs {}", chord.display(), command.name),
            Change::Remove => format!("{} has no shortcut now", command.name),
            Change::Reset => format!("{} has its default shortcut again", command.name),
        };
        let changed = self.keymap.change(
            &command.command,
            command.args.as_ref(),
            change,
            &self.platform,
            cx,
        );
        match changed {
            Ok(()) => {
                let shell = self.platform.shell_mut();
                (shell.trace_mut()).record("keymap.changed", command.id.clone());
                shell.set_status(outcome);
                self.finish_shortcut(window, cx);
            }
            Err(reason) => {
                dialog.failure = Some(reason);
                window.refresh();
            }
        }
    }

    /// Closes the dialog, which gives the keyboard back to what had it.
    fn finish_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcut_dialog = None;
        window.close_dialog(cx);
        (self.platform.shell_mut().trace_mut()).record("dialog.closed", DIALOG);
        self.close_dialog_view(window, cx);
    }
}

/// What `key` does while text is edited, in words, such as `copy`; `None` if
/// text fields do not use it.
fn editing_action(key: &Keystroke, cx: &App) -> Option<String> {
    let editor = KeyContext::parse("Input mode=editor").ok()?;
    let keymap = cx.key_bindings();
    let (bindings, _) = (keymap.borrow()).bindings_for_input(std::slice::from_ref(key), &[editor]);
    let action = (bindings.iter().map(gpui::KeyBinding::action))
        .find(|action| !action.as_any().is::<RunCommand>())?;
    let name = action.name().rsplit("::").next()?;
    let mut words = String::new();
    for letter in name.chars() {
        if letter.is_uppercase() && !words.is_empty() {
            words.push(' ');
        }
        words.extend(letter.to_lowercase());
    }
    Some(words)
}
