//! What the works tell of texts, and how the window makes parts of them stand out.

use std::ops::Range;

use retrowork_host::RawPath;
use serde::{Deserialize, Serialize};

use crate::TextLine;

/// Semantic emphasis. The workbench maps tones to theme colours.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Tone {
    #[default]
    /// Ordinary text.
    Normal,
    /// De-emphasised text.
    Muted,
    /// Informational text.
    Info,
    /// Something that is new or went well.
    Success,
    /// Text that needs attention.
    Warning,
    /// Text that reports a failure.
    Error,
}

impl Tone {
    /// The tone's name, for reports and element values.
    pub fn as_str(self) -> &'static str {
        match self {
            Tone::Normal => "normal",
            Tone::Muted => "muted",
            Tone::Info => "info",
            Tone::Success => "success",
            Tone::Warning => "warning",
            Tone::Error => "error",
        }
    }
}

/// How serious a diagnostic is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Severity {
    /// A failure that usually blocks the build or run.
    Error,
    /// A problem that does not block.
    Warning,
    /// Extra information attached to another diagnostic.
    Note,
}

impl Severity {
    /// Name shown in the Problems view.
    pub fn label(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "note",
        }
    }

    /// The tone views show the diagnostic in.
    pub fn tone(self) -> Tone {
        match self {
            Severity::Error => Tone::Error,
            Severity::Warning => Tone::Warning,
            Severity::Note => Tone::Muted,
        }
    }
}

/// A place in a text. The line and the column count from 1; the column
/// counts characters, not bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TextPoint {
    /// Line number, starting at 1.
    pub line: usize,
    /// Column in characters, starting at 1.
    pub column: usize,
}

impl TextPoint {
    /// The point at one-based `line` and `column`.
    pub fn new(line: usize, column: usize) -> Self {
        Self { line, column }
    }
}

impl Default for TextPoint {
    /// The start of the text.
    fn default() -> Self {
        Self::new(1, 1)
    }
}

impl std::fmt::Display for TextPoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.line, self.column)
    }
}

/// A part of a line of code that stands out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeMark {
    /// Its bytes in the text of the row.
    pub range: Range<usize>,
    /// The text that is to take its place, which is shown behind it.
    pub replacement: Option<String>,
}

/// The maximum number of marks, including hidden marks, in one editing session.
pub const MAX_GUTTER_MARKS: usize = 256;

/// Where the indentation of a source document comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IndentationOrigin {
    /// The editor settings.
    #[default]
    Settings,
    /// The convention for files of the document's language.
    Language,
    /// An `.editorconfig` file that applies to the document.
    EditorConfig,
    /// The settings file with this name, which belongs to the formatter of the document's
    /// language.
    Formatter(&'static str),
}

impl IndentationOrigin {
    /// The file or setting that decided, e.g. `.editorconfig`.
    pub fn label(self) -> &'static str {
        match self {
            IndentationOrigin::Settings => "settings",
            IndentationOrigin::Language => "language",
            IndentationOrigin::EditorConfig => ".editorconfig",
            IndentationOrigin::Formatter(file) => file,
        }
    }
}

/// What one Tab key press and one level of automatic indent insert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Indentation {
    /// Columns per level; also how wide a tab character is drawn.
    pub width: usize,
    /// Insert a tab character instead of `width` spaces.
    pub tabs: bool,
    /// Where the indentation setting came from.
    pub origin: IndentationOrigin,
}

impl Default for Indentation {
    fn default() -> Self {
        Self {
            width: 4,
            tabs: false,
            origin: IndentationOrigin::Settings,
        }
    }
}

impl std::fmt::Display for Indentation {
    /// Text for a status line, e.g. `Spaces: 4 (rustfmt.toml)`.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = if self.tabs { "Tabs" } else { "Spaces" };
        write!(
            formatter,
            "{kind}: {} ({})",
            self.width,
            self.origin.label()
        )
    }
}

/// Maximum revision-bound marks per plugin in a document.
pub const MAX_GUTTER_SNAPSHOT_MARKS: usize = 100_000;

/// What a tool reported about a problem besides its message. Shared, so
/// that copying a list of problems does not copy their reports.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DiagnosticDetails {
    /// The tool's name for this kind of problem, such as `E0308`.
    pub code: Option<String>,
    /// Address of a page that explains the code.
    pub link: Option<String>,
    /// The tool's own explanation of the code, as Markdown.
    pub explanation: Option<String>,
    /// The whole report as the tool printed it.
    pub rendered: Vec<TextLine>,
    /// Labelled places, notes, help and suggestions, in the tool's order.
    pub related: Vec<RelatedInformation>,
    /// Changes of the file with the problem that the tool suggests.
    /// The session of the document has them for the text as it is now.
    pub fixes: Vec<Fix>,
}

/// A change of a file that a tool suggests for a problem in it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Fix {
    /// What it does, in the words of the tool.
    pub title: String,
    /// What to replace, in the order of the text and without overlap.
    pub parts: Vec<FixPart>,
}

/// Text that a [`Fix`] replaces.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FixPart {
    /// Where the old text starts.
    pub start: TextPoint,
    /// Where the old text ends; not part of it.
    pub end: TextPoint,
    /// The lines that the old text is in, as the tool read them.
    pub lines: Vec<String>,
    /// The new text.
    pub text: String,
}

/// One remark of a [`DiagnosticDetails`], possibly about another place.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RelatedInformation {
    /// The kind of remark, such as `note` or `help`; empty for a label of a place.
    pub kind: String,
    /// What the remark says.
    pub message: String,
    /// The file and the point that the remark is about.
    pub place: Option<(RawPath, TextPoint)>,
}
