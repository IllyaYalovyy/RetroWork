//! The colours of a terminal, made from those of the theme.

use std::cell::RefCell;

use gpui::{Hsla, Rgba, component::Theme};
use retrowork_terminal::{Color, NamedColor, Rgb};

/// The least contrast of text with what is behind it.
const LEAST_CONTRAST: f32 = 4.5;

const BLACK: Rgba = grey(0.);
const WHITE: Rgba = grey(1.);

const fn grey(share: f32) -> Rgba {
    Rgba {
        r: share,
        g: share,
        b: share,
        a: 1.,
    }
}

/// The colours that programs name, on the surface of the view.
pub(crate) struct Colors {
    surface: Rgba,
    text: Rgba,
    /// Black, red, green, yellow, blue, magenta, cyan and white, and then the
    /// same ones brighter.
    named: [Rgba; 16],
    /// Text colours that were found before.
    found: RefCell<Vec<((Color, Color), Hsla)>>,
}

impl Colors {
    pub(crate) fn of(theme: &Theme) -> Self {
        let bright = |color: Hsla| mix(color.into(), WHITE, 0.25);
        let hues = [
            theme.red,
            theme.green,
            theme.yellow,
            theme.blue,
            theme.magenta,
            theme.cyan,
        ];
        let mut named = [BLACK; 16];
        for (index, hue) in hues.into_iter().enumerate() {
            named[index + 1] = hue.into();
            named[index + 9] = bright(hue);
        }
        (named[0], named[7]) = (grey(0.15), grey(0.8));
        (named[8], named[15]) = (grey(0.45), WHITE);
        Self {
            surface: theme.background.into(),
            text: theme.foreground.into(),
            named,
            found: RefCell::default(),
        }
    }

    /// The colours of text and of what is behind it, for programs that ask.
    pub(crate) fn plain(&self) -> retrowork_terminal::Colors {
        let [text, background] = [self.text, self.surface].map(|color| {
            let share = |part: f32| (part.clamp(0., 1.) * 255.).round() as u8;
            Rgb {
                r: share(color.r),
                g: share(color.g),
                b: share(color.b),
            }
        });
        retrowork_terminal::Colors { text, background }
    }

    /// The colour of a cell, or `None` for the one of the view.
    pub(crate) fn behind(&self, background: Color) -> Option<Hsla> {
        (background != Color::Named(NamedColor::Background)).then(|| self.color(background).into())
    }

    /// The colour of text on `background`. It is `text`, or as much lighter or
    /// darker as reading it takes.
    pub(crate) fn text(&self, text: Color, background: Color) -> Hsla {
        let mut found = self.found.borrow_mut();
        let pair = (text, background);
        if let Some((_, color)) = found.iter().find(|(known, _)| *known == pair) {
            return *color;
        }
        let color = readable(self.color(text), self.color(background)).into();
        found.push((pair, color));
        color
    }

    fn color(&self, color: Color) -> Rgba {
        match color {
            Color::Named(NamedColor::Background) => self.surface,
            Color::Named(NamedColor::DimForeground) => mix(self.text, self.surface, 0.35),
            Color::Named(color) => match color as usize {
                number @ 0..16 => self.named[number],
                dim if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize)
                    .contains(&dim) =>
                {
                    let color = self.named[dim - NamedColor::DimBlack as usize];
                    mix(color, self.surface, 0.35)
                }
                _ => self.text,
            },
            Color::Spec(Rgb { r, g, b }) => solid([r, g, b]),
            Color::Indexed(number) => match self.named.get(usize::from(number)) {
                Some(color) => *color,
                None => solid(numbered(number)),
            },
        }
    }
}

fn solid(shares: [u8; 3]) -> Rgba {
    let [r, g, b] = shares.map(|share| f32::from(share) / 255.);
    Rgba { r, g, b, a: 1. }
}

/// The shares of red, green and blue in the colour with a number above those
/// of the sixteen that have a name.
fn numbered(number: u8) -> [u8; 3] {
    const SHARES: [u8; 6] = [0, 95, 135, 175, 215, 255];
    match number.checked_sub(232) {
        Some(step) => [8 + step * 10; 3],
        None => [36, 6, 1].map(|size| SHARES[usize::from((number - 16) / size % 6)]),
    }
}

/// `color` with a share of `other` in it.
fn mix(color: Rgba, other: Rgba, share: f32) -> Rgba {
    color.blend(Rgba { a: share, ..other })
}

/// `color`, or the nearest one to it that can be read on `background`.
fn readable(color: Rgba, background: Rgba) -> Rgba {
    let goal = if contrast(WHITE, background) > contrast(BLACK, background) {
        WHITE
    } else {
        BLACK
    };
    (0..10u8)
        .map(|tenth| mix(color, goal, f32::from(tenth) / 10.))
        .find(|mixed| contrast(*mixed, background) >= LEAST_CONTRAST)
        .unwrap_or(goal)
}

/// How far two colours are apart in brightness, from 1 to 21.
fn contrast(one: Rgba, other: Rgba) -> f32 {
    let (one, other) = (luminance(one), luminance(other));
    (one.max(other) + 0.05) / (one.min(other) + 0.05)
}

fn luminance(color: Rgba) -> f32 {
    let light = |share: f32| {
        if share <= 0.04045 {
            share / 12.92
        } else {
            ((share + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * light(color.r) + 0.7152 * light(color.g) + 0.0722 * light(color.b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_can_be_read_on_every_background() {
        for theme in [
            Theme::from(&*gpui::component::ThemeColor::light()),
            Theme::from(&*gpui::component::ThemeColor::dark()),
        ] {
            let colors = Colors::of(&theme);
            let all = (0..=255).map(Color::Indexed);
            let backgrounds = [Color::Named(NamedColor::Background)];
            for background in backgrounds.into_iter().chain((0..16).map(Color::Indexed)) {
                let behind = colors.color(background);
                for text in all.clone() {
                    let shown = colors.text(text, background).into();
                    assert!(contrast(shown, behind) > 4.4, "{text:?} on {background:?}");
                }
            }
        }
    }

    #[test]
    fn numbered_colours_are_a_cube_and_then_greys() {
        for (number, shares) in [
            (16, [0, 0, 0]),
            (67, [95, 135, 175]),
            (196, [255, 0, 0]),
            (231, [255, 255, 255]),
            (232, [8, 8, 8]),
            (255, [238, 238, 238]),
        ] {
            assert_eq!(numbered(number), shares, "{number}");
        }
    }
}
