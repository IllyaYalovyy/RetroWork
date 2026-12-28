//! How the window looks: which theme it has and how large everything is.
//!
//! Bundled and user themes share the component library's file format. The
//! files in [`FOLDER`] beside the user's settings file are read again on change.

mod desktop;

#[cfg(target_os = "linux")]
pub(crate) use desktop::send_accents;

use std::{
    cell::{Cell, LazyCell, RefCell},
    collections::HashSet,
    fs,
    ops::RangeInclusive,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use gpui::{
    App, Rgba, Window,
    component::{
        Theme, ThemeConfig, ThemeConfigColors, ThemeMode, ThemeRegistry, ThemeSet,
        try_parse_background,
    },
};
use retrowork_platform::{
    ActivationContext, ActivationError, Choice, CommandDefinition, CommandError, CommandId, MenuId,
    Platform, Setting, SettingDefinition, Settings, Tone, core::MENU_VIEW,
    settings::read_config_text,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::theme::{LIBRARY_CODE, LIBRARY_TEXT, theme_changed};

/// Key of the setting that picks the theme.
pub const THEME_SETTING: &str = "workbench.theme";
/// Key of the setting for the size of everything in the window, in percent.
pub const SCALE_SETTING: &str = "workbench.scale";

/// Picks the theme and writes it to the user settings. Argument: `theme`, one
/// of the values of the setting.
const COMMAND_THEME: &str = "workbench.choose-theme";
/// Makes everything in the window larger or smaller. Its argument `change` is the
/// id of one of its choices.
const COMMAND_ZOOM: &str = "workbench.zoom";

/// The folder with the theme files of the user.
const FOLDER: &str = "themes";
/// The most theme files that are read, and the largest one.
const MAX_FILES: usize = 64;
const MAX_BYTES: u64 = 256 * 1024;

const HIGH_CONTRAST: &str = include_str!("../themes/high-contrast.json");
const DESKTOPS: &str = include_str!("../themes/desktops.json");
const COSMIC_AUTO: &str = "COSMIC Auto";

const NORMAL_SCALE: u32 = 100;
const SCALES: RangeInclusive<u32> = 50..=300;
const SCALE_STEP: u32 = 10;

/// What changes the scale: an id, a title and a shortcut. The shortcuts are Shift
/// with those for the size of source text.
const ZOOMS: [(&str, &str, &str); 3] = [
    ("in", "Zoom In", "ctrl-alt-+"),
    ("out", "Zoom Out", "ctrl-alt-_"),
    ("reset", "Reset Zoom", "ctrl-alt-)"),
];

/// Which theme the workbench uses.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeChoice {
    /// The light colour scheme (the default).
    #[default]
    Light,
    /// The dark colour scheme.
    Dark,
    /// Light or dark as the desktop is, following it while the program runs.
    System,
    /// The theme with this name.
    #[serde(untagged)]
    Named(String),
}

impl ThemeChoice {
    /// The name for people.
    fn label(&self) -> &str {
        match self {
            Self::Light => "Light",
            Self::Dark => "Dark",
            Self::System => "Same as the Desktop",
            Self::Named(name) => name,
        }
    }

    /// The name as part of the id of a menu item.
    fn id(&self) -> String {
        self.label().to_lowercase().replace(' ', "-")
    }
}

/// What the component library's theme was last made of.
#[derive(Clone)]
pub(crate) struct Look {
    theme: ThemeChoice,
    /// The theme of that name.
    named: Option<Rc<ThemeConfig>>,
    /// Follow both the desktop mode and its accent.
    pub(crate) cosmic_auto: bool,
    /// In percent.
    scale: u32,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::default(),
            named: None,
            cosmic_auto: false,
            scale: NORMAL_SCALE,
        }
    }
}

impl PartialEq for Look {
    fn eq(&self, other: &Self) -> bool {
        let named = [&self.named, &other.named].map(|named| named.as_ref().map(Rc::as_ptr));
        self.theme == other.theme
            && self.scale == other.scale
            && self.cosmic_auto == other.cosmic_auto
            && named[0] == named[1]
    }
}

impl Look {
    pub(crate) fn follows_desktop(&self) -> bool {
        self.theme == ThemeChoice::System || self.cosmic_auto
    }

    /// Gives the component library this look. Without a window to ask, the
    /// application tells whether the desktop is light or dark.
    pub(crate) fn apply(&self, window: Option<&mut Window>, accent: Option<Rgba>, cx: &mut App) {
        let registry = ThemeRegistry::global(cx);
        let light = Rc::clone(registry.default_light_theme());
        let dark = Rc::clone(registry.default_dark_theme());
        let default = Theme::default();
        Theme::update(cx, |theme| {
            let former = if theme.is_dark() {
                Rc::clone(&theme.dark_theme)
            } else {
                Rc::clone(&theme.light_theme)
            };
            // The library looks for fonts again when these change.
            if former.font_family.is_some() {
                theme.font_family = default.font_family;
            }
            if former.mono_font_family.is_some() {
                theme.mono_font_family = default.mono_font_family;
            }
            (theme.light_theme, theme.dark_theme) = (light, dark);
            (theme.radius, theme.radius_lg) = (default.radius, default.radius_lg);
            (theme.window_radius, theme.shadow) = (default.window_radius, default.shadow);
        });
        match (&self.named, &self.theme) {
            (Some(named), _) => Theme::change(named.mode, None, cx),
            (None, ThemeChoice::System) => Theme::sync_system_appearance(window, cx),
            (None, ThemeChoice::Dark) => Theme::change(ThemeMode::Dark, None, cx),
            (None, _) => Theme::change(ThemeMode::Light, None, cx),
        }
        Theme::update(cx, |theme| {
            let mut source_surface = None;
            if let Some(named) = &self.named {
                if self.cosmic_auto
                    && let Some(accent) = accent
                {
                    theme.apply_config(&desktop::accented(named, accent));
                } else {
                    theme.apply_config(named);
                }
                let own = named.highlight.as_ref();
                source_surface = own.and_then(|style| style.editor_background);
            }
            let source_surface = source_surface.unwrap_or(theme.background);
            // The line of the caret shows the colour of a changed line below it.
            let shade = theme.foreground.opacity(0.05);
            let style = &mut Arc::make_mut(&mut theme.highlight_theme).style;
            style.editor_background = Some(source_surface);
            style.editor_active_line = Some(shade);

            let scale = self.scale as f32 / 100.;
            theme.font_size = gpui::px(LIBRARY_TEXT * scale);
            theme.mono_font_size = gpui::px(LIBRARY_CODE * scale);
            theme.radius *= scale;
            theme.radius_lg *= scale;
        });
        theme_changed();
    }
}

/// How the user wants the window to look.
pub(crate) struct Appearance {
    theme: Setting<ThemeChoice>,
    scale: Setting<u32>,
    themes: Rc<Themes>,
    /// What Output was last told about the chosen theme.
    told: RefCell<Option<String>>,
}

impl Appearance {
    /// The look that the settings ask for now. While there is no theme with the
    /// chosen name, for example because its file is being written, it keeps the one
    /// of `shown`.
    pub(crate) fn look(&self, platform: &Platform, shown: Option<&Look>, mode: ThemeMode) -> Look {
        self.themes.refresh(platform);
        let (theme, scale) = (self.theme.get(), self.scale.get());
        let ThemeChoice::Named(name) = &theme else {
            self.told.take();
            return Look {
                theme,
                scale,
                ..Look::default()
            };
        };
        let (named, cosmic_auto) = self.themes.named(name, mode);
        let (remark, tone) = match &named {
            Some(named) => (named.remark(), Tone::Info),
            None => {
                let missing = format!("There is no theme with the name “{name}”.");
                (Some(missing), Tone::Warning)
            }
        };
        if *self.told.borrow() != remark {
            // A start does not repeat what was told when the theme was chosen.
            let is_news = shown.is_some() || named.is_none();
            if let Some(remark) = remark.as_ref().filter(|_| is_news) {
                platform.shell().output().append(remark.clone(), tone);
            }
            self.told.replace(remark);
        }
        match named {
            Some(named) => Look {
                theme,
                named: Some(named.config),
                cosmic_auto,
                scale,
            },
            None => Look {
                scale,
                ..shown.cloned().unwrap_or_default()
            },
        }
    }
}

/// A theme that is chosen by its name.
#[derive(Clone)]
struct NamedTheme {
    config: Rc<ThemeConfig>,
    /// The names of its colours that the component library ignores without a word,
    /// because it does not know the name or cannot read the colour.
    ignored: Rc<[String]>,
}

impl NamedTheme {
    /// Tells which of its colours cannot be seen anywhere.
    fn remark(&self) -> Option<String> {
        let (name, ignored) = (&self.config.name, self.ignored.join("`, `"));
        (!ignored.is_empty())
            .then(|| format!("Colours of the theme {name} without effect: `{ignored}`"))
    }
}

/// The name of a theme file and its text, or why it cannot be read.
type ThemeFile = (String, Result<String, String>);

/// The themes that are chosen by name.
struct Themes {
    /// The folder of the user. There is none without a settings file.
    folder: Option<PathBuf>,
    /// The state of the watched files in which the folder was last read.
    revision: Cell<Option<u64>>,
    files: RefCell<Vec<ThemeFile>>,
    named: RefCell<Vec<NamedTheme>>,
    /// Read only when a desktop theme is requested or the choices are listed.
    desktops: LazyCell<Vec<NamedTheme>>,
    /// Why some of the files, or themes in them, cannot be used.
    problems: RefCell<Vec<String>>,
}

impl Themes {
    fn new(folder: Option<PathBuf>) -> Self {
        let (named, problems) = read_themes(&[]);
        Self {
            folder,
            revision: Cell::default(),
            files: RefCell::default(),
            named: RefCell::new(named),
            desktops: LazyCell::new(|| theme_set(DESKTOPS).expect("bundled desktop themes")),
            problems: RefCell::new(problems),
        }
    }

    /// Reads the files again when one of them changed. New problems with them are
    /// told in Output.
    fn refresh(&self, platform: &Platform) {
        let revision = platform.settings().file_watch_revision();
        if self.revision.replace(Some(revision)) == Some(revision) {
            return;
        }
        let files = self.folder.as_deref().map_or_else(Vec::new, theme_files);
        if *self.files.borrow() == files {
            return;
        }
        let (named, problems) = read_themes(&files);
        let former = self.problems.replace(problems.clone());
        for problem in problems {
            if !former.contains(&problem) {
                platform.shell().output().append(problem, Tone::Warning);
            }
        }
        self.named.replace(named);
        self.files.replace(files);
    }

    /// Resolves a name and tells whether to follow the desktop. Automatic
    /// switching always uses the bundled pair, even if a user file shadows it.
    fn named(&self, name: &str, mode: ThemeMode) -> (Option<NamedTheme>, bool) {
        if let Some(theme) = self
            .named
            .borrow()
            .iter()
            .find(|theme| theme.config.name == name)
        {
            return (Some(theme.clone()), false);
        }
        let auto = name == COSMIC_AUTO;
        let name = match (auto, mode) {
            (true, ThemeMode::Light) => "COSMIC Light",
            (true, ThemeMode::Dark) => "COSMIC Dark",
            (false, _) => name,
        };
        let theme = self.desktops.iter().find(|theme| theme.config.name == name);
        (theme.cloned(), auto)
    }

    /// All themes that can be chosen.
    fn choices(&self) -> Vec<ThemeChoice> {
        let named = self.named.borrow();
        let choice = |theme: &NamedTheme| ThemeChoice::Named(theme.config.name.to_string());
        let mut choices = vec![ThemeChoice::Light, ThemeChoice::Dark, ThemeChoice::System];
        choices.extend(named.iter().map(choice));
        let mut ids: HashSet<_> = choices.iter().map(ThemeChoice::id).collect();
        let desktop = std::iter::once(ThemeChoice::Named(COSMIC_AUTO.to_owned()))
            .chain(self.desktops.iter().map(choice));
        choices.extend(desktop.filter(|theme| ids.insert(theme.id())));
        choices
    }
}

/// The theme files in `folder`, by name.
fn theme_files(folder: &Path) -> Vec<ThemeFile> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let mut files: Vec<_> = (entries.map(|entry| entry.path()))
        .filter(|file| {
            file.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    files.sort();
    files.truncate(MAX_FILES);
    (files.into_iter())
        .filter_map(|file| {
            let text = read_config_text(&file, MAX_BYTES).transpose()?;
            Some((file.display().to_string(), text))
        })
        .collect()
}

/// The themes with a high contrast and those of `files`, and why the others in the
/// files cannot be used.
fn read_themes(files: &[ThemeFile]) -> (Vec<NamedTheme>, Vec<String>) {
    let mut themes = Vec::new();
    let mut problems = Vec::new();
    let mut ids = [ThemeChoice::Light, ThemeChoice::Dark, ThemeChoice::System]
        .map(|theme| theme.id())
        .to_vec();
    let own = (
        "high-contrast.json".to_owned(),
        Ok(HIGH_CONTRAST.to_owned()),
    );
    for (file, text) in [&own].into_iter().chain(files) {
        let read = (text.as_deref().map_err(Clone::clone))
            .and_then(|text| theme_set(text).map_err(|error| error.to_string()));
        let set = match read {
            Ok(set) => set,
            Err(problem) => {
                problems.push(format!("{file}: {problem}"));
                continue;
            }
        };
        for theme in set {
            let name = &theme.config.name;
            let id = ThemeChoice::Named(name.to_string()).id();
            if id.is_empty() {
                problems.push(format!("{file}: a theme has no name"));
            } else if ids.contains(&id) {
                problems.push(format!("{file}: there is a theme “{name}” already"));
            } else {
                ids.push(id);
                themes.push(theme);
            }
        }
    }
    (themes, problems)
}

/// The themes in the text of a file.
fn theme_set(text: &str) -> serde_json::Result<Vec<NamedTheme>> {
    let set: ThemeSet = serde_json::from_str(text)?;
    let written: Value = serde_json::from_str(text)?;
    let known = serde_json::to_value(ThemeConfigColors::default())?;
    let is_used = |name: &str, color: &Value| {
        let is_color = |color| try_parse_background(color).is_ok();
        known.get(name).is_some() && (color.is_null() || color.as_str().is_some_and(is_color))
    };
    let written = written["themes"].as_array().into_iter().flatten();
    let themes = (set.themes.into_iter())
        .zip(written)
        .map(|(mut config, written)| {
            // The library's own themes have this mark.
            config.is_default = false;
            let colors = written["colors"].as_object().into_iter().flatten();
            let ignored = colors.filter(|(name, color)| !is_used(name, color));
            let mut ignored: Vec<_> = ignored.map(|(name, _)| name.clone()).collect();
            ignored.sort();
            NamedTheme {
                config: Rc::new(config),
                ignored: ignored.into(),
            }
        });
    Ok(themes.collect())
}

/// The scale after the change `id` of `scale`, if there is such a change.
fn zoomed(scale: u32, id: &str) -> Option<u32> {
    let scale = match id {
        "in" => (scale / SCALE_STEP + 1) * SCALE_STEP,
        "out" => scale.saturating_sub(1) / SCALE_STEP * SCALE_STEP,
        "reset" => NORMAL_SCALE,
        _ => return None,
    };
    Some(scale.clamp(*SCALES.start(), *SCALES.end()))
}

/// Registers the settings of the look, and adds View > Theme and View > Window Zoom,
/// which change them.
pub(crate) fn contribute(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    let settings = cx.require_service::<Settings>()?;
    let themes = Rc::new(Themes::new(settings.watch_user_folder(FOLDER)));
    let theme = contribute_themes(&themes, &settings, cx)?;
    let scale = contribute_zoom(settings, cx)?;
    cx.provide(Rc::new(Appearance {
        theme,
        scale,
        themes,
        told: RefCell::default(),
    }))
}

fn contribute_themes(
    themes: &Rc<Themes>,
    settings: &Rc<Settings>,
    cx: &mut ActivationContext<'_>,
) -> Result<Setting<ThemeChoice>, ActivationError> {
    let offered = Rc::clone(themes);
    let setting = SettingDefinition::new(
        THEME_SETTING,
        ThemeChoice::default(),
        "The colours of the window and editor. COSMIC Auto follows the desktop's light or dark \
         mode and uses its accent colour when available. \
         Theme files in the folder `themes` beside the settings file add more.",
    );
    let setting = cx.setting(setting.offers(move || {
        let named = |theme: ThemeChoice| (theme.clone(), theme.label().to_owned());
        offered.choices().into_iter().map(named).collect()
    }))?;

    let command = CommandId::literal(COMMAND_THEME);
    let (files, current, themes) = (Rc::clone(settings), setting.clone(), Rc::clone(themes));
    let definition = CommandDefinition::new(command.clone(), "Theme", move |cx| {
        let theme = (cx.args.and_then(|args| args.get("theme")).cloned())
            .and_then(|theme| serde_json::from_value::<ThemeChoice>(theme).ok())
            .ok_or_else(|| CommandError::InvalidArguments("unknown theme".into()))?;
        (files.set_user(THEME_SETTING, &theme, cx.shell)).map_err(CommandError::failed)
    });
    cx.register_command(definition.requires_arguments().choices(move |_, _| {
        let chosen = current.get();
        (themes.choices().into_iter())
            .map(|theme| Choice {
                id: theme.id(),
                label: theme.label().to_owned(),
                args: json!({ "theme": theme }),
                selected: theme == chosen,
                unavailable: None,
            })
            .collect()
    }))?;
    let words = &["colour", "color", "appearance", "mode"];
    cx.command_keywords(&command, words)?;
    let view = MenuId::literal(MENU_VIEW);
    cx.menu_item(view, "theme", "Theme", command, None, 203)?;
    Ok(setting)
}

fn contribute_zoom(
    settings: Rc<Settings>,
    cx: &mut ActivationContext<'_>,
) -> Result<Setting<u32>, ActivationError> {
    let setting = SettingDefinition::new(
        SCALE_SETTING,
        NORMAL_SCALE,
        "The size of everything in the window, in percent.",
    );
    let setting = cx.setting(setting.user_only().check(|scale| {
        let (least, most) = (SCALES.start(), SCALES.end());
        let is_allowed = SCALES.contains(scale);
        (is_allowed.then_some(())).ok_or_else(|| format!("must be from {least} to {most}"))
    }))?;

    let command = CommandId::literal(COMMAND_ZOOM);
    let current = setting.clone();
    let definition = CommandDefinition::new(command.clone(), "Window Zoom", move |cx| {
        let change = (cx.args.and_then(|args| args.get("change"))).and_then(Value::as_str);
        let scale = change
            .and_then(|change| zoomed(current.get(), change))
            .ok_or_else(|| CommandError::InvalidArguments("unknown change".into()))?;
        (settings.set_user(SCALE_SETTING, &scale, cx.shell)).map_err(CommandError::failed)?;
        cx.shell.set_status(format!("Window zoom {scale}%"));
        Ok(())
    });
    let change = |id: &str| json!({ "change": id });
    cx.register_command(definition.requires_arguments().choices(move |_, _| {
        ZOOMS
            .map(|(id, title, _)| Choice {
                id: id.into(),
                label: title.into(),
                args: change(id),
                selected: false,
                unavailable: None,
            })
            .into()
    }))?;
    let words = &["scale", "size", "larger", "smaller", "interface"];
    cx.command_keywords(&command, words)?;
    for (id, _, key) in ZOOMS {
        cx.key_binding(key, command.clone(), Some(change(id)))?;
    }
    let view = MenuId::literal(MENU_VIEW);
    cx.menu_item(view, "zoom", "Window Zoom", command, None, 204)?;
    Ok(setting)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_files_add_themes_and_tell_what_has_no_effect() {
        let files = [
            (
                "mine.json",
                r##"{ "themes": [
                    { "name": "Evening", "mode": "dark", "colors": {
                        "background": "#101020", "border": "#12", "backgroud": "#101020"
                    } },
                    { "name": "Dark" }
                ] }"##,
            ),
            ("broken.json", "{"),
        ];
        let files = files.map(|(name, text)| (name.to_owned(), Ok(text.to_owned())));
        let (themes, problems) = read_themes(&files);
        let remarks: Vec<_> = (themes.iter())
            .map(|theme| (theme.config.name.as_str(), theme.remark()))
            .collect();
        let ignored = "Colours of the theme Evening without effect: `backgroud`, `border`";
        assert_eq!(
            remarks,
            [
                ("High Contrast Light", None),
                ("High Contrast Dark", None),
                ("Evening", Some(ignored.to_owned())),
            ]
        );
        assert_eq!(problems[0], "mine.json: there is a theme “Dark” already");
        assert!(problems[1].starts_with("broken.json: EOF"), "{problems:?}");
    }

    #[gpui::test]
    fn automatic_colours_do_not_change_a_fixed_theme_with_the_same_palette(
        cx: &mut gpui::TestAppContext,
    ) {
        let themes = Themes::new(None);
        let look = |name: &str, mode| {
            let (named, cosmic_auto) = themes.named(name, mode);
            Look {
                theme: ThemeChoice::Named(name.to_owned()),
                named: Some(named.unwrap().config),
                cosmic_auto,
                scale: 150,
            }
        };
        cx.update(|cx| {
            gpui::init(cx);
            let automatic = look(COSMIC_AUTO, ThemeMode::Dark);
            assert!(automatic.follows_desktop());
            automatic.apply(None, None, cx);
            let original = Theme::global(cx).clone();
            let gold = gpui::rgb(0xdeba6f);
            automatic.apply(None, Some(gold), cx);
            let tinted = Theme::global(cx);
            assert_eq!(tinted.link, gpui::Hsla::from(gold));
            assert_ne!(tinted.selection, original.selection);
            assert_eq!(tinted.radius, original.radius);
            assert_eq!(
                tinted.highlight_theme.style.syntax,
                original.highlight_theme.style.syntax
            );

            let fixed = look("COSMIC Dark", ThemeMode::Light);
            assert!(!fixed.follows_desktop());
            fixed.apply(None, Some(gold), cx);
            assert_eq!(Theme::global(cx).colors, original.colors);
            assert_eq!(Theme::global(cx).highlight_theme, original.highlight_theme);
        });
    }

    #[test]
    fn user_themes_keep_their_names_and_menu_ids() {
        let themes = Themes::new(None);
        let files = theme_set(
            r#"{ "themes": [
            {"name": "COSMIC Auto", "mode": "light"},
            {"name": "COSMIC Dark", "mode": "light"},
            {"name": "kde-breeze-light", "mode": "dark"}
        ] }"#,
        )
        .unwrap();
        themes.named.borrow_mut().extend(files);
        let choices = themes.choices();
        for name in ["COSMIC Auto", "COSMIC Dark", "kde-breeze-light"] {
            let choice = ThemeChoice::Named(name.to_owned());
            let matches: Vec<_> = choices
                .iter()
                .filter(|item| item.id() == choice.id())
                .collect();
            assert_eq!(matches, [&choice]);
            let (theme, auto) = themes.named(name, ThemeMode::Dark);
            assert!(!auto);
            assert_eq!(
                theme.unwrap().config.mode.is_dark(),
                name == "kde-breeze-light"
            );
        }
    }

    #[test]
    fn zooming_goes_by_steps_and_stays_in_bounds() {
        let steps = [
            (100, "in"),
            (105, "in"),
            (105, "out"),
            (300, "in"),
            (50, "out"),
            (170, "reset"),
        ];
        let scales = steps.map(|(scale, change)| zoomed(scale, change).unwrap());
        assert_eq!(scales, [110, 110, 100, 300, 50, 100]);
    }
}
