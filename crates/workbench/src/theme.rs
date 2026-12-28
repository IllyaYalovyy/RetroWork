//! Colours and metrics of the workbench.
//!
//! The colours come from the component library's theme, so the workbench is
//! light or dark with the rest of the library's controls. The library's theme
//! needs an application context to read, and drawing code asks for colours
//! deep inside element builders where none is at hand, so the colours are
//! copied once per frame by [`use_theme`] into this thread's [`Palette`].
//! GPUI draws on one thread, so the copy is the one the frame uses.
//!
//! Sizes are written as they are at a scale of 100%, and [`px`] turns them into
//! those of the frame. The size of the library's text tells the scale, because
//! the library's own controls follow it.

use std::cell::Cell;

use anstyle::{AnsiColor, Color, Effects};
use gpui::{
    App, FontStyle, FontWeight, HighlightStyle, Hsla, Pixels, Rgba, StrikethroughStyle,
    UnderlineStyle,
    component::{ActiveTheme as _, Theme},
};
use retrowork_platform::Tone;

pub(crate) const MENU_BAR_HEIGHT: f32 = 24.;
pub(crate) const TOOLBAR_HEIGHT: f32 = 32.;
pub(crate) const TAB_STRIP_HEIGHT: f32 = 24.;
pub(crate) const STATUS_BAR_HEIGHT: f32 = 22.;
/// Minimum height of the menu bar, toolbar and status bar together.
pub const CHROME_HEIGHT: f32 = MENU_BAR_HEIGHT + TOOLBAR_HEIGHT + STATUS_BAR_HEIGHT;
pub(crate) const ROW_HEIGHT: f32 = 20.;
/// The least a dock may leave of the window for the documents.
pub(crate) const MIN_DOCUMENT_SIZE: f32 = 120.;
pub(crate) const FONT_SIZE: f32 = 13.;

/// The size of the component library's text at a scale of 100%, and that of its
/// code.
pub(crate) const LIBRARY_TEXT: f32 = 16.;
pub(crate) const LIBRARY_CODE: f32 = 13.;

/// The colours one frame draws with.
#[derive(Clone, Copy)]
struct Palette {
    chrome: Rgba,
    chrome_dark: Rgba,
    surface: Rgba,
    source_surface: Rgba,
    stripe: Rgba,
    border: Rgba,
    border_light: Rgba,
    text: Rgba,
    text_muted: Rgba,
    hover: Rgba,
    selection: Rgba,
    selection_text: Rgba,
    quiet_selection: Rgba,
    accent: Rgba,
    matched: Rgba,
    info: Rgba,
    success: Rgba,
    warning: Rgba,
    error: Rgba,
    /// Red, green, yellow, blue, magenta and cyan, as programs print them.
    named: [Rgba; 6],
}

/// Adjusts an opaque text colour toward black or white in steps of 10%
/// until its contrast against the given solid background reaches 4.5 to 1.
pub fn readable(color: Rgba, background: Rgba) -> Rgba {
    let (white, black) = (gpui::white().to_rgb(), gpui::black().to_rgb());
    let goal = if contrast(white, background) > contrast(black, background) {
        white
    } else {
        black
    };
    (0..10u8)
        .map(|tenth| color.blend(goal.alpha(f32::from(tenth) / 10.)))
        .find(|mixed| contrast(*mixed, background) >= 4.5)
        .unwrap_or(goal)
}

/// How far two colours are apart in brightness, from 1 to 21.
pub fn contrast(one: Rgba, other: Rgba) -> f32 {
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

/// The colour `signal` pulled toward the one of the text, so that it stays
/// readable on the surface in both light and dark themes. They are mixed as
/// light, since a mix of hues would be another colour.
fn toned(text: Rgba, signal: Rgba) -> Rgba {
    text.blend(Rgba { a: 0.6, ..signal })
}

impl Palette {
    fn of(theme: &Theme) -> Self {
        let text = Rgba::from(theme.foreground);
        let tone = |signal: Hsla| toned(text, signal.into());
        // Colours of labels and icons have to stay readable on it.
        let tint = if theme.mode.is_dark() { 0.5 } else { 0.28 };
        Self {
            chrome: theme.tab_bar.into(),
            chrome_dark: theme.secondary.into(),
            surface: theme.background.into(),
            source_surface: (theme.highlight_theme.style.editor_background)
                .unwrap_or(theme.background)
                .into(),
            stripe: theme.list_even.opacity(1.).into(),
            border: theme.border.into(),
            border_light: theme.border.opacity(0.5).into(),
            text: theme.foreground.into(),
            text_muted: theme.muted_foreground.into(),
            hover: theme.list_hover.into(),
            selection: theme.list_active_border.opacity(tint).into(),
            selection_text: theme.foreground.into(),
            quiet_selection: theme.foreground.opacity(0.09).into(),
            accent: theme.link.into(),
            matched: theme.blue.into(),
            info: tone(theme.info),
            success: tone(theme.success),
            warning: tone(theme.warning),
            error: tone(theme.danger),
            named: [
                theme.red,
                theme.green,
                theme.yellow,
                theme.blue,
                theme.magenta,
                theme.cyan,
            ]
            .map(tone),
        }
    }

    /// The colour in which a program printed, for text on the surface.
    fn printed(&self, color: Color) -> Rgba {
        let [red, green, yellow, blue, magenta, cyan] = self.named;
        let named = |color: AnsiColor| match color.bright(false) {
            AnsiColor::Red => red,
            AnsiColor::Green => green,
            AnsiColor::Yellow => yellow,
            AnsiColor::Blue => blue,
            AnsiColor::Magenta => magenta,
            AnsiColor::Cyan => cyan,
            AnsiColor::White => self.text,
            _ => self.text_muted,
        };
        let shares = match color {
            Color::Ansi(color) => return named(color),
            Color::Rgb(color) => [color.r(), color.g(), color.b()],
            Color::Ansi256(color) => match color.into_ansi() {
                Some(color) => return named(color),
                None => numbered(color.index()),
            },
        };
        let [r, g, b] = shares.map(|share| f32::from(share) / 255.);
        toned(self.text, Rgba { r, g, b, a: 1. })
    }
}

/// The shares of red, green and blue in a colour of a terminal by its number,
/// which is above those of the sixteen colours with a name.
fn numbered(number: u8) -> [u8; 3] {
    const SHARES: [u8; 6] = [0, 95, 135, 175, 215, 255];
    match number.checked_sub(232) {
        Some(grey) => [8 + grey * 10; 3],
        None => [36, 6, 1].map(|step| SHARES[usize::from(number - 16) / step % SHARES.len()]),
    }
}

thread_local! {
    static PALETTE: Cell<Option<Palette>> = const { Cell::new(None) };
    static SCALE: Cell<f32> = const { Cell::new(1.) };
    static CHANGES: Cell<u32> = const { Cell::new(0) };
}

/// Notes that the component library has another theme now.
pub(crate) fn theme_changed() {
    CHANGES.set(CHANGES.get() + 1);
}

/// How often the theme changed so far. What keeps its colours has to choose them
/// again when this is another number.
pub(crate) fn theme_changes() -> u32 {
    CHANGES.get()
}

/// Whether `theme` is one of the library's own two. The workbench has more
/// colours for these than they say themselves.
pub(crate) fn is_own_theme(theme: &Theme) -> bool {
    let config = if theme.mode.is_dark() {
        &theme.dark_theme
    } else {
        &theme.light_theme
    };
    config.is_default
}

/// Copies the colours and the scale of the component library's current theme
/// for this frame.
pub(crate) fn use_theme(cx: &App) {
    let theme = cx.theme();
    PALETTE.set(Some(Palette::of(theme)));
    SCALE.set(f32::from(theme.font_size) / LIBRARY_TEXT);
}

/// What is `size` pixels at a scale of 100%, in pixels at the scale of the window.
pub(crate) fn scaled(size: f32) -> f32 {
    size * SCALE.get()
}

/// The size that `measured` pixels of the window have at a scale of 100%.
pub(crate) fn unscaled(measured: Pixels) -> f32 {
    f32::from(measured) / SCALE.get()
}

/// `size` pixels at the scale of the window. Everything the workbench and its
/// plugins draw is given in these, so that it grows and shrinks as a whole. Use
/// GPUI's own `px` for what was measured in the window, and for lines that are
/// one pixel wide at every scale.
pub fn px(size: f32) -> Pixels {
    gpui::px(scaled(size))
}

/// The size of source text in a font of `size` pixels. Whole pixels keep it sharp.
pub(crate) fn text_size(size: u32) -> Pixels {
    gpui::px(scaled(size as f32).round())
}

fn palette() -> Palette {
    PALETTE
        .get()
        .unwrap_or_else(|| Palette::of(&Theme::default()))
}

pub(crate) fn chrome() -> Rgba {
    palette().chrome
}
pub(crate) fn chrome_dark() -> Rgba {
    palette().chrome_dark
}
pub(crate) fn surface() -> Rgba {
    palette().surface
}
/// The background of source text. A theme can give it another one than the views.
pub(crate) fn source_surface() -> Rgba {
    palette().source_surface
}
/// The background of every other row of a table.
pub(crate) fn stripe() -> Rgba {
    palette().stripe
}
pub(crate) fn border() -> Rgba {
    palette().border
}
pub(crate) fn border_light() -> Rgba {
    palette().border_light
}
pub(crate) fn text() -> Rgba {
    palette().text
}
pub(crate) fn text_muted() -> Rgba {
    palette().text_muted
}
pub(crate) fn hover() -> Rgba {
    palette().hover
}
pub(crate) fn selection() -> Rgba {
    palette().selection
}
pub(crate) fn selection_text() -> Rgba {
    palette().selection_text
}
/// The selection of a view without the keyboard.
pub(crate) fn quiet_selection() -> Rgba {
    palette().quiet_selection
}
pub(crate) fn accent() -> Rgba {
    palette().accent
}
/// The letters of a name that a query matches.
pub(crate) fn matched() -> Rgba {
    palette().matched
}

/// How text looks here that a program printed in `style`.
pub(crate) fn printed(style: anstyle::Style) -> HighlightStyle {
    let palette = palette();
    let has = |effect| style.get_effects().contains(effect);
    let color = |color: Option<Color>| color.map(|color| Hsla::from(palette.printed(color)));
    let (mut text, mut background) = (color(style.get_fg_color()), color(style.get_bg_color()));
    if has(Effects::INVERT) {
        (text, background) = (background, text.or(Some(palette.text.into())));
    }
    HighlightStyle {
        color: text,
        background_color: background.map(|color| color.opacity(0.3)),
        font_weight: has(Effects::BOLD).then_some(FontWeight::BOLD),
        font_style: has(Effects::ITALIC).then_some(FontStyle::Italic),
        underline: has(Effects::UNDERLINE).then(|| UnderlineStyle {
            thickness: gpui::px(1.),
            ..Default::default()
        }),
        strikethrough: has(Effects::STRIKETHROUGH).then(|| StrikethroughStyle {
            thickness: gpui::px(1.),
            ..Default::default()
        }),
        fade_out: has(Effects::DIMMED).then_some(0.4),
    }
}

pub(crate) fn tone(tone: Tone) -> Rgba {
    let palette = palette();
    match tone {
        Tone::Normal => palette.text,
        Tone::Muted => palette.text_muted,
        Tone::Info => palette.info,
        Tone::Success => palette.success,
        Tone::Warning => palette.warning,
        Tone::Error => palette.error,
    }
}

#[cfg(test)]
mod tests {
    use super::numbered;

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
