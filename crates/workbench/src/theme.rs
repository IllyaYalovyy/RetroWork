//! Colours and metrics of the workbench.
//!
//! The colours come from the component library's theme, so the workbench is
//! light or dark with the rest of the library's controls. The library's theme
//! needs an application context to read, and drawing code asks for colours
//! deep inside element builders where none is at hand, so the colours are
//! copied once per frame by [`use_theme`] into this thread's [`Palette`].
//! GPUI draws on one thread, so the copy is the one the frame uses.

use std::{cell::Cell, rc::Rc, sync::Arc};

use anstyle::{AnsiColor, Color, Effects};
use gpui::{
    App, FontStyle, FontWeight, HighlightStyle, Hsla, Rgba, StrikethroughStyle, UnderlineStyle,
    component::{ActiveTheme as _, Theme, ThemeMode},
    px,
};
use retrowork_platform::{
    ActivationContext, ActivationError, Choice, CommandDefinition, CommandError, CommandId, MenuId,
    SettingDefinition, Settings, Tone, core::MENU_VIEW,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub(crate) const MENU_BAR_HEIGHT: f32 = 24.;
pub(crate) const TOOLBAR_HEIGHT: f32 = 32.;
pub(crate) const TAB_STRIP_HEIGHT: f32 = 24.;
pub(crate) const STATUS_BAR_HEIGHT: f32 = 22.;
/// Minimum height of the menu bar, toolbar and status bar together.
pub const CHROME_HEIGHT: f32 = MENU_BAR_HEIGHT + TOOLBAR_HEIGHT + STATUS_BAR_HEIGHT;
pub(crate) const ROW_HEIGHT: f32 = 20.;
/// The least a dock may leave of the window for the documents, in logical pixels.
pub(crate) const MIN_DOCUMENT_SIZE: f32 = 120.;
pub(crate) const FONT_SIZE: f32 = 13.;

/// Key of the setting that picks the theme.
pub const THEME_SETTING: &str = "workbench.theme";
/// Picks the theme and writes it to the user settings. Argument: `theme`, one
/// of the values of the setting.
pub const COMMAND_THEME: &str = "workbench.choose-theme";

/// Which theme the workbench uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeChoice {
    #[default]
    /// The light colour scheme (the default).
    Light,
    /// The dark colour scheme.
    Dark,
    /// Light or dark as the desktop is, following it while the program runs.
    System,
}

impl ThemeChoice {
    const ALL: [Self; 3] = [Self::Light, Self::Dark, Self::System];

    fn label(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::Dark => "Dark",
            Self::System => "Same as the Desktop",
        }
    }

    /// Makes the component library's theme the one chosen. Without a window
    /// to ask, `System` reads the application's idea of the desktop theme.
    pub(crate) fn apply(self, window: Option<&mut gpui::Window>, cx: &mut App) {
        match self {
            ThemeChoice::Light => Theme::change(ThemeMode::Light, window, cx),
            ThemeChoice::Dark => Theme::change(ThemeMode::Dark, window, cx),
            ThemeChoice::System => Theme::sync_system_appearance(window, cx),
        }
        // The line of the caret shows the colour of a changed line below it.
        Theme::update(cx, |theme| {
            let shade = theme.foreground.opacity(0.05);
            let highlight = Arc::make_mut(&mut theme.highlight_theme);
            highlight.style.editor_active_line = Some(shade);
        });
    }
}

/// Registers [`THEME_SETTING`], provides the handle that reads it, and adds
/// View > Theme, which changes it.
pub(crate) fn contribute(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    let themes = ThemeChoice::ALL.map(|theme| (theme, theme.label()));
    let theme = SettingDefinition::new(
        THEME_SETTING,
        ThemeChoice::default(),
        "The colours of the window: light, dark, or those of the desktop.",
    );
    let setting = Rc::new(cx.setting(theme.one_of(themes))?);
    let settings = cx.require_service::<Settings>()?;
    let current = Rc::clone(&setting);
    let command = CommandId::literal(COMMAND_THEME);
    cx.register_command(
        CommandDefinition::new(command.clone(), "Theme", move |cx| {
            let theme = (cx.args.and_then(|args| args.get("theme")).cloned())
                .and_then(|theme| serde_json::from_value::<ThemeChoice>(theme).ok())
                .ok_or_else(|| CommandError::InvalidArguments("unknown theme".into()))?;
            (settings.set_user(THEME_SETTING, &theme, cx.shell)).map_err(CommandError::failed)
        })
        .requires_arguments()
        .choices(move |_, _| {
            (ThemeChoice::ALL.into_iter())
                .map(|theme| Choice {
                    id: theme.label().to_lowercase().replace(' ', "-"),
                    label: theme.label().into(),
                    args: json!({ "theme": theme }),
                    selected: current.get() == theme,
                    unavailable: None,
                })
                .collect()
        }),
    )?;
    cx.command_keywords(
        &CommandId::literal(COMMAND_THEME),
        &["colour", "color", "appearance", "mode"],
    )?;
    let view = MenuId::literal(MENU_VIEW);
    cx.menu_item(view, "theme", "Theme", command, None, 203)?;
    cx.provide(setting)
}

/// The colours one frame draws with.
#[derive(Clone, Copy)]
struct Palette {
    chrome: Rgba,
    chrome_dark: Rgba,
    surface: Rgba,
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
}

/// Copies the component library's current theme colours for this frame.
pub(crate) fn use_theme(cx: &App) {
    let palette = Palette::of(cx.theme());
    PALETTE.set(Some(palette));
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
            thickness: px(1.),
            ..Default::default()
        }),
        strikethrough: has(Effects::STRIKETHROUGH).then(|| StrikethroughStyle {
            thickness: px(1.),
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
