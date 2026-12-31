//! The description of Rust.

use retrowork_editor::{BlockComment, ClosingPair, LineComment, Quoted, SourceLanguage};

use crate::{EXTENSIONS, LANGUAGE};

/// The single quote is left out, because it can begin a lifetime or a label.
const CLOSING_PAIRS: &[ClosingPair] = &[
    pair("(", ")"),
    pair("[", "]"),
    pair("{", "}"),
    pair("\"", "\""),
];

const fn pair(open: &'static str, close: &'static str) -> ClosingPair {
    ClosingPair {
        open,
        close,
        code_only: true,
    }
}

/// Those with a `b` or a `c` in front only need rules of their own if they are raw.
const QUOTED: &[Quoted] = &[
    Quoted {
        escapes: true,
        ..Quoted::new("\"", "\"")
    },
    raw("r\""),
    raw("br\""),
    raw("cr\""),
    Quoted {
        escapes: true,
        is_character: true,
        ..Quoted::new("'", "'")
    },
];

const fn raw(open: &'static str) -> Quoted {
    Quoted {
        fence: Some('#'),
        ..Quoted::new(open, "\"")
    }
}

pub(super) fn description() -> SourceLanguage {
    SourceLanguage {
        name: LANGUAGE,
        extensions: EXTENSIONS,
        line_comment: Some(LineComment {
            documentation: &["///", "//!"],
            ..LineComment::new("//")
        }),
        block_comment: Some(BlockComment {
            open: "/*",
            close: "*/",
            nests: true,
        }),
        quoted: QUOTED,
        closing_pairs: CLOSING_PAIRS,
        match_brackets: true,
        ..SourceLanguage::default()
    }
}

#[cfg(test)]
mod tests {
    use retrowork_platform::brackets::matching_bracket;

    use super::*;

    #[test]
    fn brackets_in_comments_and_literals_of_rust_do_not_count() {
        for text in [
            "(// )\n)",
            "(/* ) /* ) */ ) */)",
            "(\"a\\\")\")",
            "(b\")\")",
            "(r#\" \" ) \"#)",
            "(br\")\\\")",
            "(cr##\")\"#\"##)",
            "(bar\")\")",
            "(')', '\\'', 'é', b')')",
            "(&'static str)",
        ] {
            let pair = matching_bracket(&description(), text, 0);
            assert_eq!(pair, Some((0, text.len() - 1)), "{text}");
        }
    }
}
