//! What the keys of the keyboard mean in a terminal.

use alacritty_terminal::{grid::Scroll, term::TermMode};

/// A key that was pressed while a terminal has the keyboard.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyPress<'a> {
    /// The name of the key, such as `a`, `enter` or `f5`.
    pub key: &'a str,
    /// The text that it types.
    pub text: Option<&'a str>,
    /// Whether Ctrl is held.
    pub ctrl: bool,
    /// Whether Alt is held.
    pub alt: bool,
    /// Whether Shift is held. It is not, for a character that needs it.
    pub shift: bool,
}

/// What a terminal does with a key.
#[derive(Clone, Debug)]
pub enum Meaning {
    /// The program gets these bytes.
    Input(Vec<u8>),
    /// The view moves through the lines that left the screen.
    Scroll(Scroll),
    /// The selected text goes to the clipboard.
    Copy,
    /// The program gets the text on the clipboard.
    Paste,
}

impl KeyPress<'_> {
    /// What the key does in a terminal whose program asked for `mode`. `None`
    /// leaves it to the shortcuts of the application.
    ///
    /// Programs get what they can have a use for: everything that types or
    /// moves, and letters with Ctrl or with Alt. The application keeps two
    /// modifiers together, and the function keys as long as no program fills
    /// the whole screen.
    pub fn meaning(&self, mode: TermMode) -> Option<Meaning> {
        let is_full_screen = mode.contains(TermMode::ALT_SCREEN);
        match (self.ctrl, self.alt, self.shift, self.key) {
            (true, false, true, "c") => Some(Meaning::Copy),
            (true, false, true, "v") | (false, false, true, "insert") => Some(Meaning::Paste),
            (false, false, true, "pageup") if !is_full_screen => {
                Some(Meaning::Scroll(Scroll::PageUp))
            }
            (false, false, true, "pagedown") if !is_full_screen => {
                Some(Meaning::Scroll(Scroll::PageDown))
            }
            (false, false, true, "home") if !is_full_screen => Some(Meaning::Scroll(Scroll::Top)),
            (false, false, true, "end") if !is_full_screen => Some(Meaning::Scroll(Scroll::Bottom)),
            (true, true, ..) | (true, _, true, _) | (_, true, true, _) => None,
            _ => self.input(mode).map(Meaning::Input),
        }
    }

    /// The bytes by which programs know the key, as xterm sends them.
    fn input(&self, mode: TermMode) -> Option<Vec<u8>> {
        // The number that stands for the modifiers in a sequence.
        let held = 1 + u8::from(self.shift) + 2 * u8::from(self.alt) + 4 * u8::from(self.ctrl);
        let moves = |letter: char| match held {
            1 if mode.contains(TermMode::APP_CURSOR) => format!("\x1bO{letter}"),
            1 => format!("\x1b[{letter}"),
            _ => format!("\x1b[1;{held}{letter}"),
        };
        let edits = |number: u8| match held {
            1 => format!("\x1b[{number}~"),
            _ => format!("\x1b[{number};{held}~"),
        };
        let bytes = match self.key {
            "up" => moves('A'),
            "down" => moves('B'),
            "right" => moves('C'),
            "left" => moves('D'),
            "home" => moves('H'),
            "end" => moves('F'),
            "insert" if !self.ctrl => edits(2),
            "delete" => edits(3),
            "pageup" if !self.ctrl => edits(5),
            "pagedown" if !self.ctrl => edits(6),
            "tab" if self.shift => "\x1b[Z".into(),
            // Deletes a word.
            "backspace" if self.ctrl => "\x17".into(),
            key if self.ctrl => char::from(with_ctrl(key)?).into(),
            "tab" if !self.alt => "\t".into(),
            "enter" => self.after_escape("\r"),
            "backspace" => self.after_escape("\x7f"),
            "escape" => self.after_escape("\x1b"),
            "space" => self.after_escape(self.text.unwrap_or(" ")),
            key if function_key(key).is_some() => {
                let is_for_program = held == 1 && mode.contains(TermMode::ALT_SCREEN);
                function_key(key).filter(|_| is_for_program)?.into()
            }
            key if self.alt => {
                let text = self.text.unwrap_or(key);
                (text.chars().count() == 1).then(|| self.after_escape(text))?
            }
            _ => self.text?.into(),
        };
        Some(bytes.into_bytes())
    }

    /// `text`, or what Alt makes of it: programs know that by an escape
    /// character before it.
    fn after_escape(&self, text: &str) -> String {
        let escape = if self.alt { "\x1b" } else { "" };
        format!("{escape}{text}")
    }
}

/// The control character that Ctrl makes of a key.
fn with_ctrl(key: &str) -> Option<u8> {
    match key.as_bytes() {
        b"space" | b"@" => Some(0),
        b"/" => Some(0x1f),
        [letter @ (b'a'..=b'z' | b'[' | b'\\' | b']' | b'^' | b'_')] => Some(letter & 0x1f),
        _ => None,
    }
}

fn function_key(key: &str) -> Option<&'static str> {
    Some(match key {
        "f1" => "\x1bOP",
        "f2" => "\x1bOQ",
        "f3" => "\x1bOR",
        "f4" => "\x1bOS",
        "f5" => "\x1b[15~",
        "f6" => "\x1b[17~",
        "f7" => "\x1b[18~",
        "f8" => "\x1b[19~",
        "f9" => "\x1b[20~",
        "f10" => "\x1b[21~",
        "f11" => "\x1b[23~",
        "f12" => "\x1b[24~",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the key of `chord`, which types `text`, does.
    fn meaning(chord: &str, text: Option<&str>, mode: TermMode) -> String {
        let mut press = KeyPress {
            text,
            ..KeyPress::default()
        };
        let mut rest = chord;
        while let Some((modifier, key)) = rest.split_once('-').filter(|(_, key)| !key.is_empty()) {
            match modifier {
                "ctrl" => press.ctrl = true,
                "alt" => press.alt = true,
                _ => press.shift = true,
            }
            rest = key;
        }
        press.key = rest;
        match press.meaning(mode) {
            Some(Meaning::Input(bytes)) => String::from_utf8(bytes).unwrap(),
            Some(other) => format!("{other:?}"),
            None => "application".into(),
        }
    }

    #[test]
    fn programs_get_what_types_and_moves_and_the_application_the_rest() {
        let plain = TermMode::empty();
        for (chord, text, expected) in [
            ("a", Some("a"), "a"),
            ("shift-a", Some("A"), "A"),
            ("ж", Some("ж"), "ж"),
            ("space", Some(" "), " "),
            ("enter", None, "\r"),
            ("shift-enter", None, "\r"),
            ("alt-enter", None, "\x1b\r"),
            ("tab", None, "\t"),
            ("shift-tab", None, "\x1b[Z"),
            ("escape", None, "\x1b"),
            ("backspace", None, "\x7f"),
            ("alt-backspace", None, "\x1b\x7f"),
            ("ctrl-backspace", None, "\x17"),
            ("ctrl-c", None, "\x03"),
            ("ctrl-w", None, "\x17"),
            ("ctrl-space", None, "\0"),
            ("ctrl-/", None, "\x1f"),
            ("alt-b", Some("b"), "\x1bb"),
            ("alt-.", Some("."), "\x1b."),
            ("up", None, "\x1b[A"),
            ("ctrl-left", None, "\x1b[1;5D"),
            ("alt-right", None, "\x1b[1;3C"),
            ("shift-end", None, "Scroll(Bottom)"),
            ("delete", None, "\x1b[3~"),
            ("ctrl-delete", None, "\x1b[3;5~"),
            ("pageup", None, "\x1b[5~"),
            ("shift-pageup", None, "Scroll(PageUp)"),
            ("ctrl-shift-c", None, "Copy"),
            ("ctrl-shift-v", None, "Paste"),
            ("shift-insert", None, "Paste"),
            ("f5", None, "application"),
            ("shift-f2", None, "application"),
            ("alt-f1", None, "application"),
            ("ctrl-tab", None, "application"),
            ("ctrl-0", None, "application"),
            ("ctrl-,", None, "application"),
            ("ctrl-`", None, "application"),
            ("ctrl-pagedown", None, "application"),
            ("ctrl-shift-f", None, "application"),
            ("ctrl-alt-e", None, "application"),
            ("alt-shift-t", Some("T"), "application"),
            ("menu", None, "application"),
        ] {
            assert_eq!(meaning(chord, text, plain), expected, "{chord}");
        }
    }

    #[test]
    fn a_program_that_fills_the_screen_gets_more_keys() {
        let full = TermMode::ALT_SCREEN | TermMode::APP_CURSOR;
        for (chord, expected) in [
            ("up", "\x1bOA"),
            ("shift-up", "\x1b[1;2A"),
            ("f1", "\x1bOP"),
            ("f10", "\x1b[21~"),
            ("shift-f10", "application"),
            ("shift-pageup", "\x1b[5;2~"),
        ] {
            assert_eq!(meaning(chord, None, full), expected, "{chord}");
        }
    }
}
