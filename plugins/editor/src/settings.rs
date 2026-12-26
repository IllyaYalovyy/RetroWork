//! The editor's settings: the font, the default indentation, and what is drawn
//! with the text.

use std::rc::Rc;

use retrowork_platform::{
    ActivationContext, ActivationError, Setting, SettingDefinition, SourceStyle,
};

use crate::indentation::{FileIndentation, MAX_WIDTH};

/// Smallest and largest font size accepted, in pixels.
pub(crate) const FONT_SIZES: std::ops::RangeInclusive<u32> = 6..=72;
/// The font size of a new installation.
pub(crate) const FONT_SIZE: u32 = 13;

/// Gives the font and indentation of a file, from the settings in effect now
/// and what the file's configuration files decided.
pub(crate) type StyleOf = Rc<dyn Fn(&FileIndentation) -> SourceStyle>;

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
}

impl EditorSettings {
    /// Registers `editor.font-family`, `editor.font-size`, `editor.tab-width`,
    /// `editor.insert-spaces`, `editor.soft-wrap`, `editor.show-whitespace` and
    /// `editor.indent-guides`.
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
             indent insert, from 1 to 16. An .editorconfig or rustfmt.toml value \
             for the file takes precedence.",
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
            "Indent with spaces; false indents with tab characters. An \
             .editorconfig or rustfmt.toml value for the file takes precedence.",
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
        Ok(Self {
            font_family: cx.setting(font)?,
            font_size: cx.setting(size)?,
            tab_width: cx.setting(width)?,
            insert_spaces: cx.setting(spaces)?,
            soft_wrap: cx.setting(wrap)?,
            whitespace: cx.setting(whitespace)?,
            indent_guides: cx.setting(guides)?,
        })
    }

    /// A function that reads the settings each time it is called.
    pub(crate) fn style_of(self: Rc<Self>) -> StyleOf {
        Rc::new(move |file| SourceStyle {
            font_family: self.font_family.get(),
            font_size: self.font_size.get(),
            indentation: file.apply(self.tab_width.get(), !self.insert_spaces.get()),
            soft_wrap: self.soft_wrap.get(),
            whitespace: self.whitespace.get(),
            indent_guides: self.indent_guides.get(),
        })
    }
}
