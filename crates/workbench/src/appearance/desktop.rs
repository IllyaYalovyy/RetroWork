//! Desktop accents for the automatic COSMIC theme.

use std::rc::Rc;

use gpui::{
    Hsla, Rgba,
    component::{Colorize as _, ThemeConfig, try_parse_color},
};

use crate::theme::readable;

/// Tint a copy so choosing a fixed theme always restores the original colours.
/// GPUI derives links, the caret and the button states from the primary colour.
pub(super) fn accented(base: &Rc<ThemeConfig>, accent: Rgba) -> Rc<ThemeConfig> {
    let color = |value: Option<&str>| try_parse_color(value?).ok();
    let (Some(surface), Some(background)) = (
        color(base.colors.secondary.as_deref()),
        color(base.colors.background.as_deref()),
    ) else {
        return Rc::clone(base);
    };
    let mut theme = (**base).clone();
    let dark = theme.mode.is_dark();
    let colors = &mut theme.colors;
    // The secondary surface has less contrast with text than the editor and tabs.
    let accent = Hsla::from(readable(accent, surface.into()));
    let toward = if dark { gpui::white() } else { gpui::black() };
    colors.primary = Some(accent.to_hex().into());
    colors.primary_hover = Some(accent.blend(toward.opacity(0.12)).to_hex().into());
    colors.primary_active = Some(accent.blend(toward.opacity(0.24)).to_hex().into());
    colors.ring = colors.primary.clone();
    let tint = |opacity| Some(accent.opacity(opacity).to_hex().into());
    colors.selection = tint(if dark { 0.26 } else { 0.21 });
    colors.list_active = tint(0.19);
    colors.list_active_border = tint(if dark { 0.47 } else { 0.75 });
    colors.accent = Some(background.blend(accent.opacity(0.17)).to_hex().into());
    if let Some(style) = &mut theme.highlight {
        style.editor_active_line_number = Some(accent);
    }
    Rc::new(theme)
}

#[cfg(target_os = "linux")]
fn rgb(color: ashpd::desktop::Color) -> Option<Rgba> {
    let channels = [color.red(), color.green(), color.blue()];
    if !channels.iter().all(|part| (0.0..=1.0).contains(part)) {
        return None;
    }
    let [r, g, b] = channels.map(|part| part as f32);
    Some(Rgba { r, g, b, a: 1. })
}

/// Subscribe before reading so a change during startup cannot be missed.
/// With no portal or no preference, the bundled accent stays in effect.
#[cfg(target_os = "linux")]
pub(crate) async fn send_accents(mut sender: futures::channel::mpsc::Sender<Option<Rgba>>) {
    use futures::{SinkExt as _, StreamExt as _};

    let Ok(settings) = ashpd::desktop::settings::Settings::new().await else {
        return;
    };
    let changes = settings.receive_accent_color_changed().await;
    if let Ok(first) = settings.accent_color().await
        && sender.send(rgb(first)).await.is_err()
    {
        return;
    }
    if let Ok(mut changes) = changes {
        while let Some(color) = changes.next().await {
            if sender.send(rgb(color)).await.is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        appearance::{COSMIC_AUTO, Themes},
        contrast,
    };
    use gpui::component::{Theme, ThemeMode};

    fn check_text(name: &str, text: Hsla, background: Hsla) {
        let ratio = contrast(text.into(), background.into());
        assert!(
            ratio >= 4.5,
            "{name}: {text:?} on {background:?} has contrast {ratio}"
        );
    }

    #[test]
    fn desktop_palettes_cover_workbench_and_source_text() {
        let themes = Themes::new(None);
        assert_eq!(themes.desktops.len(), 8);
        for named in themes.desktops.iter() {
            assert_eq!(named.remark(), None);
            let mut theme = Theme::default();
            theme.apply_config(&named.config);
            let name = theme.theme_name();
            assert_eq!(theme.is_dark(), name.ends_with("Dark"));
            for surface in [
                theme.background,
                theme.tab_bar,
                theme.secondary,
                theme.list_hover,
                theme.popover,
            ] {
                for color in [
                    theme.foreground,
                    theme.muted_foreground,
                    theme.link,
                    theme.blue,
                ] {
                    check_text(name, color, surface);
                }
            }
            check_text(name, theme.primary_foreground, theme.primary);
            let editor = &theme.highlight_theme.style;
            let surface = editor.editor_background.unwrap();
            check_text(name, editor.editor_foreground.unwrap(), surface);
            check_text(name, editor.editor_line_number.unwrap(), surface);
            for kind in [
                "comment",
                "comment.doc",
                "keyword",
                "function",
                "type",
                "preproc",
                "number",
                "string",
                "string.escape",
                "label",
            ] {
                check_text(
                    name,
                    editor.syntax.style(kind).unwrap().color.unwrap(),
                    surface,
                );
            }
        }
    }

    #[test]
    fn automatic_accents_keep_text_readable_and_leave_the_fixed_pair_alone() {
        let themes = Themes::new(None);
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let (named, auto) = themes.named(COSMIC_AUTO, mode);
            assert!(auto);
            let base = named.unwrap().config;
            assert_eq!(base.mode, mode);
            let original = base.colors.primary.clone();
            for hex in [
                0x000000, 0xffffff, 0x808080, 0xdeba6f, 0x00525a, 0x00ff00, 0x0000ff,
            ] {
                let mut theme = Theme::default();
                theme.apply_config(&accented(&base, gpui::rgb(hex)));
                check_text(&base.name, theme.link, theme.background);
                check_text(&base.name, theme.primary_foreground, theme.primary);
                assert_eq!(theme.primary, theme.link);
                assert_eq!(theme.primary, theme.ring);
                assert_eq!(theme.primary, theme.caret);
                assert_eq!(theme.primary, theme.selection.alpha(1.));
                if (mode.is_dark() && hex == 0xdeba6f) || (!mode.is_dark() && hex == 0x00525a) {
                    assert_eq!(theme.primary, Hsla::from(gpui::rgb(hex)));
                }
                assert_eq!(base.colors.primary, original);
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn invalid_or_unset_portal_colours_use_the_bundled_accent() {
        assert_eq!(
            rgb((0., 0.5, 1.).into()),
            Some(Rgba {
                r: 0.,
                g: 0.5,
                b: 1.,
                a: 1.
            })
        );
        for value in [-1., 1.1, f64::INFINITY, f64::NAN] {
            assert_eq!(rgb((0., value, 0.).into()), None);
        }
    }
}
