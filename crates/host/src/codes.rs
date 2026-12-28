//! The look that programs give to what they print.

use std::ops::Range;

use anstream::adapter::WinconBytes;
use anstyle::Style;

/// The parts of a text that have a look of their own, as bytes, in order and
/// without overlap.
pub type Styles = Vec<(Range<usize>, Style)>;

/// A printed line as a terminal shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Printed {
    /// The line without escape codes and without a line break.
    pub text: String,
    /// The parts for which the program chose a look.
    pub styles: Styles,
}

impl Printed {
    /// Keeps only the bytes `kept` of the text.
    fn crop(&mut self, kept: Range<usize>) {
        crop(&mut self.text, &mut self.styles, kept);
    }
}

/// Keeps only the bytes `kept` of a text and its styles.
pub fn crop(text: &mut String, styles: &mut Styles, kept: Range<usize>) {
    text.truncate(kept.end);
    text.drain(..kept.start);
    styles.retain_mut(|(part, _)| {
        let (start, end) = (part.start.max(kept.start), part.end.min(kept.end));
        *part = start - kept.start..end.max(start) - kept.start;
        part.start < part.end
    });
}

/// Takes the escape codes of a terminal out of what a program prints. A colour
/// lasts until the program changes it, also over line breaks.
#[derive(Clone, Debug, Default)]
pub struct EscapeCodes(WinconBytes);

impl EscapeCodes {
    /// The next line that the program printed.
    pub fn read(&mut self, printed: &str) -> Printed {
        let mut line = Printed::default();
        // The byte after the line ends a code that the line leaves open.
        for bytes in [printed.as_bytes(), b"\x18"] {
            for (style, part) in self.0.extract_next(bytes) {
                let start = line.text.len();
                line.text.push_str(&part);
                if !style.is_plain() {
                    line.styles.push((start..line.text.len(), style));
                }
            }
        }
        // After a carriage return the program prints over the line so far.
        let end = line.text.trim_end_matches('\r').len();
        let start = line.text[..end].rfind('\r').map_or(0, |at| at + 1);
        if start > 0 || end < line.text.len() {
            line.crop(start..end);
        }
        line
    }
}

/// Lets [`Styles`] travel in messages.
pub mod styles {
    use std::ops::Range;

    use anstyle::{Ansi256Color, Color, Effects, RgbColor, Style};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::Styles;

    /// The effects in the order of their bits.
    const EFFECTS: [Effects; 12] = [
        Effects::BOLD,
        Effects::DIMMED,
        Effects::ITALIC,
        Effects::UNDERLINE,
        Effects::DOUBLE_UNDERLINE,
        Effects::CURLY_UNDERLINE,
        Effects::DOTTED_UNDERLINE,
        Effects::DASHED_UNDERLINE,
        Effects::BLINK,
        Effects::INVERT,
        Effects::HIDDEN,
        Effects::STRIKETHROUGH,
    ];

    #[derive(Serialize, Deserialize)]
    enum Colour {
        /// One of the 16 that the theme of the terminal defines.
        Named(u8),
        Indexed(u8),
        Exact(u8, u8, u8),
    }

    impl From<Color> for Colour {
        fn from(colour: Color) -> Self {
            match colour {
                Color::Ansi(named) => Self::Named(Ansi256Color::from_ansi(named).index()),
                Color::Ansi256(indexed) => Self::Indexed(indexed.index()),
                Color::Rgb(RgbColor(red, green, blue)) => Self::Exact(red, green, blue),
            }
        }
    }

    impl From<Colour> for Color {
        fn from(colour: Colour) -> Self {
            match colour {
                Colour::Named(index) => (Ansi256Color(index).into_ansi())
                    .map_or(Self::Ansi256(Ansi256Color(index)), Self::Ansi),
                Colour::Indexed(index) => Self::Ansi256(Ansi256Color(index)),
                Colour::Exact(red, green, blue) => Self::Rgb(RgbColor(red, green, blue)),
            }
        }
    }

    #[derive(Serialize, Deserialize)]
    struct Look {
        text: Option<Colour>,
        background: Option<Colour>,
        underline: Option<Colour>,
        effects: u16,
    }

    /// Writes the styles.
    pub fn serialize<S: Serializer>(styles: &Styles, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(styles.iter().map(|(part, style)| {
            let effects = (EFFECTS.iter().enumerate())
                .filter(|(_, effect)| style.get_effects().contains(**effect))
                .fold(0, |bits, (index, _)| bits | 1 << index);
            let look = Look {
                text: style.get_fg_color().map(Colour::from),
                background: style.get_bg_color().map(Colour::from),
                underline: style.get_underline_color().map(Colour::from),
                effects,
            };
            (part.clone(), look)
        }))
    }

    /// Reads what [`serialize`] wrote.
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Styles, D::Error> {
        let read = Vec::<(Range<usize>, Look)>::deserialize(deserializer)?;
        let styles = read.into_iter().map(|(part, look)| {
            let effects = (EFFECTS.iter().enumerate())
                .filter(|(index, _)| look.effects & 1 << index != 0)
                .fold(Effects::new(), |effects, (_, effect)| effects | *effect);
            let style = Style::new()
                .fg_color(look.text.map(Color::from))
                .bg_color(look.background.map(Color::from))
                .underline_color(look.underline.map(Color::from))
                .effects(effects);
            (part, style)
        });
        Ok(styles.collect())
    }
}

#[cfg(test)]
mod tests {
    use anstyle::{AnsiColor, RgbColor};
    use serde::{Deserialize, Serialize};

    use super::*;

    /// The text of `line` and what is styled in it.
    fn parts(line: &Printed) -> (&str, Vec<(&str, Style)>) {
        let styled = (line.styles.iter())
            .map(|(part, style)| (&line.text[part.clone()], *style))
            .collect();
        (&line.text, styled)
    }

    #[test]
    fn a_line_shows_what_was_printed_last_over_it() {
        let mut codes = EscapeCodes::default();
        let green = AnsiColor::Green.on_default();
        let line = codes.read("10%\r\x1b[32m100%\x1b[0m done\r");
        assert_eq!(parts(&line), ("100% done", vec![("100%", green)]));
        // A code that was cut off or never ended takes nothing of the next line.
        for open in ["cut \x1b[3", "title \x1b]0;name"] {
            let shown = codes.read(open);
            assert_eq!(shown.text, open.split('\x1b').next().unwrap());
            assert_eq!(codes.read("Hello").text, "Hello");
        }
    }

    #[test]
    fn styles_travel_without_loss() {
        #[derive(Debug, PartialEq, Serialize, Deserialize)]
        struct Message(#[serde(with = "styles")] Styles);
        let looks = [
            AnsiColor::BrightRed.on_default().bold().strikethrough(),
            AnsiColor::White.on(AnsiColor::Black).italic(),
            Style::new()
                .fg_color(Some(anstyle::Ansi256Color(9).into()))
                .bg_color(Some(RgbColor(1, 2, 3).into()))
                .underline_color(Some(anstyle::Ansi256Color(200).into()))
                .effects(anstyle::Effects::CURLY_UNDERLINE | anstyle::Effects::INVERT),
        ];
        let sent = Message(looks.into_iter().map(|look| (3..7, look)).collect());
        assert_eq!(crate::wire::copy(&sent).unwrap(), sent);
    }
}
