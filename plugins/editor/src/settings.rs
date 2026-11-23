//! The editor's settings: font and the default indentation.

use std::rc::Rc;

use retrowork_platform::{
    ActivationContext, ActivationError, Setting, SettingDefinition, SourceStyle,
};

use crate::indentation::{FileIndentation, MAX_WIDTH};

/// Smallest and largest font size accepted, in pixels.
const FONT_SIZES: std::ops::RangeInclusive<u32> = 6..=72;

/// Gives the font and indentation of a file, from the settings in effect now
/// and what the file's configuration files decided.
pub(crate) type StyleOf = Rc<dyn Fn(&FileIndentation) -> SourceStyle>;

/// The registered editor settings. Reading them gives the values in effect at
/// that moment, so open editors follow a changed settings file.
pub(crate) struct EditorSettings {
    font_family: Setting<String>,
    font_size: Setting<u32>,
    tab_width: Setting<usize>,
    insert_spaces: Setting<bool>,
}

impl EditorSettings {
    /// Registers `editor.font-family`, `editor.font-size`, `editor.tab-width`
    /// and `editor.insert-spaces`.
    pub(crate) fn register(cx: &mut ActivationContext<'_>) -> Result<Self, ActivationError> {
        let font = SettingDefinition::new(
            "editor.font-family",
            String::new(),
            "Font family of source text. Empty uses the theme's monospace font; \
             a family that is not installed falls back to another font.",
        );
        let size = SettingDefinition::new(
            "editor.font-size",
            13_u32,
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
        Ok(Self {
            font_family: cx.setting(font)?,
            font_size: cx.setting(size)?,
            tab_width: cx.setting(width)?,
            insert_spaces: cx.setting(spaces)?,
        })
    }

    /// A function that reads the settings each time it is called.
    pub(crate) fn style_of(self) -> StyleOf {
        Rc::new(move |file| SourceStyle {
            font_family: self.font_family.get(),
            font_size: self.font_size.get(),
            indentation: file.apply(self.tab_width.get(), !self.insert_spaces.get()),
        })
    }
}
