//! Editing rules of common file types that need no plugin of their own.

use retrowork_platform::{BlockComment, ClosingPair, LineComment, Quoted, SourceLanguage};

const ROUND: ClosingPair = pair("(", ")");
const SQUARE: ClosingPair = pair("[", "]");
const CURLY: ClosingPair = pair("{", "}");
const DOUBLE: ClosingPair = pair("\"", "\"");
const SINGLE: ClosingPair = pair("'", "'");

const fn pair(open: &'static str, close: &'static str) -> ClosingPair {
    ClosingPair {
        open,
        close,
        code_only: true,
    }
}

const MARKUP_COMMENT: BlockComment = BlockComment {
    open: "<!--",
    close: "-->",
    nests: false,
};

/// A string between double quotes, with a backslash before a sign that would end it.
const STRING: Quoted = Quoted {
    escapes: true,
    ..Quoted::new("\"", "\"")
};

const SHELL_QUOTES: &[Quoted] = &[
    STRING,
    Quoted {
        escapes: true,
        ..Quoted::new("$'", "'")
    },
    Quoted::new("'", "'"),
];

/// The languages of configuration, documentation and scripts.
pub(crate) fn common() -> Vec<SourceLanguage> {
    vec![
        SourceLanguage {
            name: "toml",
            extensions: &["toml"],
            line_comment: Some(LineComment::new("#")),
            closing_pairs: &[SQUARE, CURLY, DOUBLE, SINGLE],
            ..SourceLanguage::default()
        },
        SourceLanguage {
            name: "yaml",
            extensions: &["yaml", "yml"],
            file_names: &[".clang-format", ".clang-tidy"],
            line_comment: Some(LineComment::new("#")),
            closing_pairs: &[SQUARE, CURLY, DOUBLE, SINGLE],
            indentation: Some((2, false)),
            ..SourceLanguage::default()
        },
        SourceLanguage {
            name: "json",
            extensions: &["json", "jsonc", "jsonl"],
            line_comment: Some(LineComment::new("//")),
            block_comment: Some(BlockComment {
                open: "/*",
                close: "*/",
                nests: false,
            }),
            quoted: &[STRING],
            closing_pairs: &[SQUARE, CURLY, DOUBLE],
            match_brackets: true,
            indentation: Some((2, false)),
            ..SourceLanguage::default()
        },
        SourceLanguage {
            name: "markdown",
            extensions: &["md", "markdown"],
            block_comment: Some(MARKUP_COMMENT),
            closing_pairs: &[ROUND, SQUARE, CURLY],
            indentation: Some((2, false)),
            ..SourceLanguage::default()
        },
        SourceLanguage {
            name: "bash",
            extensions: &["sh", "bash", "zsh"],
            file_names: &[".bashrc", ".profile", ".zshrc", ".env", ".envrc"],
            interpreters: &["sh", "bash", "dash", "zsh", "ksh"],
            line_comment: Some(LineComment {
                after_space: true,
                ..LineComment::new("#")
            }),
            quoted: SHELL_QUOTES,
            escapes_code: true,
            closing_pairs: &[ROUND, SQUARE, CURLY, DOUBLE, SINGLE],
            match_brackets: true,
            ..SourceLanguage::default()
        },
        SourceLanguage {
            name: "make",
            extensions: &["mk", "mak"],
            file_names: &["Makefile", "makefile", "GNUmakefile"],
            line_comment: Some(LineComment::new("#")),
            closing_pairs: &[ROUND, CURLY],
            indentation: Some((4, true)),
            ..SourceLanguage::default()
        },
        SourceLanguage {
            name: "html",
            extensions: &["html", "htm"],
            block_comment: Some(MARKUP_COMMENT),
            closing_pairs: &[DOUBLE],
            indentation: Some((2, false)),
            ..SourceLanguage::default()
        },
        SourceLanguage {
            name: "xml",
            grammar: Some("html"),
            extensions: &["xml", "svg", "xsd", "xsl", "plist"],
            block_comment: Some(MARKUP_COMMENT),
            closing_pairs: &[DOUBLE],
            indentation: Some((2, false)),
            ..SourceLanguage::default()
        },
        SourceLanguage {
            name: "diff",
            extensions: &["diff", "patch"],
            ..SourceLanguage::default()
        },
        // Its instructions are commands with their arguments.
        SourceLanguage {
            name: "dockerfile",
            grammar: Some("bash"),
            extensions: &["dockerfile"],
            file_names: &["Dockerfile", "Containerfile"],
            line_comment: Some(LineComment::new("#")),
            closing_pairs: &[ROUND, SQUARE, CURLY, DOUBLE, SINGLE],
            ..SourceLanguage::default()
        },
        // There is no grammar for these.
        SourceLanguage {
            name: "ini",
            extensions: &[
                "ini", "cfg", "conf", "desktop", "service", "socket", "timer", "mount",
            ],
            file_names: &[".editorconfig", ".gitconfig", ".gitmodules", ".npmrc"],
            line_comment: Some(LineComment::new("#")),
            closing_pairs: &[SQUARE, DOUBLE],
            ..SourceLanguage::default()
        },
        SourceLanguage {
            name: "gitignore",
            file_names: &[".gitignore", ".dockerignore", ".ignore", ".gitattributes"],
            line_comment: Some(LineComment::new("#")),
            ..SourceLanguage::default()
        },
    ]
}
