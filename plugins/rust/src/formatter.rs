//! The settings of rustfmt that say how code is indented.

use retrowork_editor::{FormatterIndentation, FormatterSettings};

/// Where rustfmt finds its settings, and what they say about the indentation.
pub(crate) const RUSTFMT: FormatterSettings = FormatterSettings {
    language: crate::LANGUAGE,
    files: &["rustfmt.toml", ".rustfmt.toml"],
    read,
};

/// A value of another type is left out, as rustfmt itself reports it.
fn read(text: &str) -> Result<FormatterIndentation, String> {
    let settings = (text.parse::<toml::Table>()).map_err(|error| error.message().to_owned())?;
    let width = settings.get("tab_spaces").and_then(toml::Value::as_integer);
    Ok(FormatterIndentation {
        width: width.and_then(|width| width.try_into().ok()),
        tabs: settings.get("hard_tabs").and_then(toml::Value::as_bool),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_indentation_is_read() {
        let found = |width, tabs| Ok(FormatterIndentation { width, tabs });
        for (text, expected) in [
            ("", found(None, None)),
            ("max_width = 90\ntab_spaces = 2\n", found(Some(2), None)),
            ("hard_tabs = true", found(None, Some(true))),
            ("tab_spaces = \"two\"\nhard_tabs = 1\n", found(None, None)),
            ("tab_spaces = -1", found(None, None)),
        ] {
            assert_eq!(read(text), expected, "{text}");
        }
        assert!(read("tab_spaces = [").is_err());
    }
}
