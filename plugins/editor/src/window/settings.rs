//! The editor's settings: the font, the default indentation, what is drawn with
//! the text, and what a save does to the ends of lines.

use std::rc::Rc;

use retrowork_platform::{
    ActivationContext, ActivationError, Indentation, IndentationOrigin, LineBreak, Setting,
    SettingDefinition, SourceLanguage, SourceStyle,
};

use crate::{
    file_config::{FileConfig, FormatterIndentation, FormatterSettings},
    window::{
        auto_save::AutoSave,
        line_ends::{LineEnds, Trimmed},
    },
};

/// Smallest and largest font size accepted, in pixels.
pub(crate) const FONT_SIZES: std::ops::RangeInclusive<u32> = 6..=72;
/// The font size of a new installation.
pub(crate) const FONT_SIZE: u32 = 13;

/// Widest level of indentation; wider values in a file are shortened to it.
pub(crate) const MAX_WIDTH: usize = 16;

/// How a file is shown and saved.
pub(crate) struct FileRules {
    pub(crate) style: SourceStyle,
    pub(crate) line_ends: LineEnds,
}

/// Gives the rules for a file, from the settings in effect now and what was
/// decided for the file before them.
pub(crate) type RulesOf = Rc<dyn Fn(&Decided) -> FileRules>;

/// The registered editor settings. Reading them gives the values in effect at
/// that moment, so open editors follow a changed settings file.
pub(crate) struct EditorSettings {
    font_family: Setting<String>,
    pub(crate) font_size: Setting<u32>,
    tab_width: Setting<usize>,
    insert_spaces: Setting<bool>,
    pub(crate) soft_wrap: Setting<bool>,
    pub(crate) whitespace: Setting<bool>,
    pub(crate) indent_guides: Setting<bool>,
    pub(crate) breadcrumbs: Setting<bool>,
    continue_comments: Setting<bool>,
    trimmed: Setting<Trimmed>,
    final_break: Setting<bool>,
    pub(crate) auto_save: Setting<AutoSave>,
}

impl EditorSettings {
    /// Registers `editor.font-family`, `editor.font-size`, `editor.tab-width`,
    /// `editor.insert-spaces`, `editor.soft-wrap`, `editor.show-whitespace`,
    /// `editor.indent-guides`, `editor.breadcrumbs`, `editor.trim-line-ends`,
    /// `editor.final-line-break` and `editor.auto-save`.
    pub(crate) fn register(cx: &mut ActivationContext<'_>) -> Result<Self, ActivationError> {
        let font = SettingDefinition::new(
            "editor.font-family",
            String::new(),
            "Font family of source text. Empty uses the theme's monospace font; \
             a family that is not installed falls back to another font.",
        );
        let size = SettingDefinition::new(
            "editor.font-size",
            FONT_SIZE,
            "Font size of source text, in pixels, from 6 to 72.",
        )
        .check(|size| {
            if FONT_SIZES.contains(size) {
                Ok(())
            } else {
                Err("must be between 6 and 72".into())
            }
        });
        let width = SettingDefinition::new(
            "editor.tab-width",
            4_usize,
            "Columns of one indentation level: what the Tab key and automatic \
             indent insert, from 1 to 16. A value for the file takes precedence \
             that is in the settings of its formatter or in an .editorconfig.",
        )
        .check(|width| {
            if (1..=MAX_WIDTH).contains(width) {
                Ok(())
            } else {
                Err("must be between 1 and 16".into())
            }
        });
        let spaces = SettingDefinition::new(
            "editor.insert-spaces",
            true,
            "Indent with spaces, not with tab characters. A value for the file takes \
             precedence that is in the settings of its formatter or in an \
             .editorconfig.",
        );
        let wrap = SettingDefinition::new(
            "editor.soft-wrap",
            false,
            "Continue a line that is too long in the next row, instead of \
             scrolling sideways.",
        );
        let whitespace = SettingDefinition::new(
            "editor.show-whitespace",
            false,
            "Mark spaces and tabs in source text.",
        );
        let guides = SettingDefinition::new(
            "editor.indent-guides",
            true,
            "Draw a line for each level of indentation.",
        );
        let breadcrumbs = SettingDefinition::new(
            "editor.breadcrumbs",
            true,
            "Say above the text in which project and folder the file is, and in \
             which code the caret is. A part of that line leads to what is beside \
             it.",
        );
        let comments = SettingDefinition::new(
            "editor.continue-comments",
            true,
            "Start the next line of a comment with Enter. A comment goes on when \
             Enter splits it between two words. At its end one for the documentation \
             always does, and any other after a space or when its next line is there \
             already.",
        );
        let trimmed = SettingDefinition::new(
            "editor.trim-line-ends",
            Trimmed::default(),
            "Which lines lose the spaces and tabs at their ends when a file is \
             saved. `trim_trailing_whitespace` in an .editorconfig for the file \
             takes precedence.",
        )
        .one_of([
            (Trimmed::None, "None"),
            (Trimmed::Edited, "Edited lines"),
            (Trimmed::All, "All lines"),
        ]);
        let final_break = SettingDefinition::new(
            "editor.final-line-break",
            false,
            "End the last line with a line break when a file is saved. \
             `insert_final_newline` in an .editorconfig for the file takes \
             precedence.",
        );
        let auto_save = SettingDefinition::new(
            "editor.auto-save",
            AutoSave::default(),
            "When changed files are saved without a command. A file with a conflict \
             is left to you.",
        )
        .one_of([
            (AutoSave::Never, "Never"),
            (AutoSave::Leaving, "When I go to another file or window"),
        ]);
        Ok(Self {
            font_family: cx.setting(font)?,
            font_size: cx.setting(size)?,
            tab_width: cx.setting(width)?,
            insert_spaces: cx.setting(spaces)?,
            soft_wrap: cx.setting(wrap)?,
            whitespace: cx.setting(whitespace)?,
            indent_guides: cx.setting(guides)?,
            breadcrumbs: cx.setting(breadcrumbs)?,
            continue_comments: cx.setting(comments)?,
            trimmed: cx.setting(trimmed)?,
            final_break: cx.setting(final_break)?,
            auto_save: cx.setting(auto_save)?,
        })
    }

    /// A function that reads the settings each time it is called.
    pub(crate) fn rules_of(self: Rc<Self>) -> RulesOf {
        Rc::new(move |file| FileRules {
            style: SourceStyle {
                font_family: self.font_family.get(),
                font_size: self.font_size.get(),
                indentation: file.apply(self.tab_width.get(), !self.insert_spaces.get()),
                soft_wrap: self.soft_wrap.get(),
                whitespace: self.whitespace.get(),
                indent_guides: self.indent_guides.get(),
                breadcrumbs: self.breadcrumbs.get(),
                continue_comments: self.continue_comments.get(),
            },
            line_ends: file.line_ends(LineEnds {
                trimmed: self.trimmed.get(),
                final_break: self.final_break.get(),
                line_break: None,
            }),
        })
    }
}

/// What is decided for a file before the editor settings. A part that is open is `None`
/// and comes from them.
#[derive(Clone, Debug, Default)]
pub(crate) struct Decided {
    width: Option<usize>,
    tabs: Option<bool>,
    /// The first that decided about the indentation.
    origin: Option<IndentationOrigin>,
    trims_lines: Option<bool>,
    final_break: Option<bool>,
    line_break: Option<LineBreak>,
}

impl Decided {
    /// Decides for a file of `language`. Each part of the indentation comes from the
    /// first of these that sets it: the settings of the formatter, the `.editorconfig`
    /// files, and the convention of the language.
    pub(crate) fn new(
        config: &FileConfig,
        language: Option<&SourceLanguage>,
        formatters: &[FormatterSettings],
    ) -> Self {
        let mut decided = Self {
            trims_lines: config.trims_lines,
            final_break: config.final_break,
            line_break: config.line_break,
            ..Self::default()
        };
        let known = language.map(|language| language.name);
        let formatter = formatters.iter().find(|it| Some(it.language) == known);
        if let Some(settings) = formatter
            && let Some(found) =
                (config.formatters.iter()).find(|found| found.language == settings.language)
            && let Some(file) = settings.files.first()
        {
            let FormatterIndentation { width, tabs } = found.indentation;
            decided.fill(width, tabs, IndentationOrigin::Formatter(file));
        }
        decided.fill(config.width, config.tabs, IndentationOrigin::EditorConfig);
        if let Some((width, tabs)) = language.and_then(|language| language.indentation) {
            decided.fill(Some(width), Some(tabs), IndentationOrigin::Language);
        }
        decided
    }

    /// Takes over the parts that are still open.
    fn fill(&mut self, width: Option<usize>, tabs: Option<bool>, origin: IndentationOrigin) {
        let width = width
            .filter(|width| *width > 0)
            .map(|width| width.min(MAX_WIDTH));
        if width.is_none() && tabs.is_none() {
            return;
        }
        self.width = self.width.or(width);
        self.tabs = self.tabs.or(tabs);
        self.origin = self.origin.or(Some(origin));
    }

    /// The ends of the lines for these files and the editor settings.
    pub(crate) fn line_ends(&self, settings: LineEnds) -> LineEnds {
        let trimmed = |trims| if trims { Trimmed::All } else { Trimmed::None };
        LineEnds {
            trimmed: self.trims_lines.map_or(settings.trimmed, trimmed),
            final_break: self.final_break.unwrap_or(settings.final_break),
            line_break: self.line_break.or(settings.line_break),
        }
    }

    /// The indentation for these files and the editor settings.
    pub(crate) fn apply(&self, width: usize, tabs: bool) -> Indentation {
        Indentation {
            width: self.width.unwrap_or(width),
            tabs: self.tabs.unwrap_or(tabs),
            origin: self.origin.unwrap_or_default(),
        }
    }
}
