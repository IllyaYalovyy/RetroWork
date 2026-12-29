//! Toolkit-independent view content.
//!
//! A module describes *what* a view shows with these models and reacts to
//! [`ViewEvent`]s; the workbench decides how to draw them. Because the models
//! carry no UI toolkit types, the same contract can later be served by a
//! process plugin, and module logic is testable without a window.
//!
//! Row and line collections are reference counted: a provider builds them when
//! its data changes and hands out cheap clones on every frame.

use std::{ops::Range, path::PathBuf, rc::Rc, sync::Arc};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    changes::Staged,
    command::{CommandContext, CommandError},
    document_session::DocumentSession,
    form::{BarModel, FieldInput, FormModel},
    id::CommandId,
    shell::Shell,
    text_log::{TextLine, TextLog},
};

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

/// A request to move a source document's cursor to `point`. `serial` grows
/// with every request, so asking for the same place twice moves the cursor
/// back there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reveal {
    /// The place to move the cursor to.
    pub point: TextPoint,
    /// Request counter; a larger value than the previous request makes it new.
    pub serial: u64,
}

/// What a name in a program stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum NameKind {
    /// A module, namespace or package.
    Module,
    /// A structure or class.
    Struct,
    /// An enumeration.
    Enum,
    /// One of the values of an enumeration.
    Variant,
    /// A trait or interface.
    Trait,
    /// Any other type, such as an alias or a type parameter.
    Type,
    /// An implementation of methods for a type.
    Implementation,
    /// A constant or static.
    Constant,
    /// A function that belongs to no type.
    Function,
    /// A function that belongs to a type.
    Method,
    /// A macro.
    Macro,
    /// A field or property.
    Field,
    /// A local variable or parameter.
    Variable,
    /// A word of the language itself.
    Keyword,
    /// A name for a piece of code to insert.
    Snippet,
    /// Any other name.
    Other,
}

/// What a labeled row represents, independent of its controls and artwork.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RowKind {
    /// A kind with no specific presentation.
    Unknown,
    /// An open or failed project. The active project supplies build and run context.
    Project {
        /// Whether it supplies the build and run context.
        active: bool,
    },
    /// A build package or dependency.
    Package,
    /// A build target.
    Target,
    /// A source module.
    Module,
    /// A source module that only tests use.
    TestModule,
    /// A directory or a group of related rows.
    Folder,
    /// A configured generated-source group, directory or file.
    GeneratedSource,
    /// A file.
    File,
    /// A computer or container that a window can work on.
    Computer,
    /// A Git worktree.
    Repository,
    /// A branch of a Git repository.
    Branch {
        /// Whether it is one of a remote repository.
        remote: bool,
    },
    /// A commit. Who made it and when stand at the end of its row.
    Commit,
    /// The files under review.
    Review,
    /// The files that Git could not merge.
    Merge,
    /// A text search match.
    Match,
    /// A name that a program declares.
    Name(NameKind),
    /// A name in a running program, whose detail is the value it has.
    Value,
    /// A problem that a tool reported.
    Problem(Severity),
    /// Something that runs or ran, such as a test.
    Run(RunState),
    /// An explanation shown in full, on several lines in a narrow tree.
    Message,
    /// A line of tool output shown in full as the tool printed it, in a
    /// fixed-width font so that marks under a quoted line stay aligned.
    Output,
    /// Tries a failed operation again. One click activates it, like a button,
    /// and its label is shown in full.
    Retry,
}

/// How something that ran ended, or that it still runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    /// It has not ended yet.
    Running,
    /// It ended well.
    Passed,
    /// It ended with a failure.
    Failed,
    /// It was left out on purpose.
    Ignored,
    /// It ended without a result, such as after a stop.
    Unfinished,
}

impl RunState {
    /// The state in words.
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Ignored => "ignored",
            Self::Unfinished => "no result",
        }
    }
}

/// The state of the item of a tree row: a short sign at the right end and the
/// colour of the label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowMark {
    /// What it says in words, such as `Modified`. Empty for a mark that only
    /// leads the eye.
    pub meaning: &'static str,
    /// The sign shown, such as `M`. Without one only the label has the colour.
    pub sign: &'static str,
    /// The colour.
    pub tone: Tone,
}

/// How many things of one kind a module knows about a file, such as open comments.
/// Lists of files and the headers of a review show it beside the name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileCount {
    /// How many there are.
    pub count: usize,
    /// What one of them is called, such as `comment`.
    pub what: &'static str,
    /// The file name, without extension, of an icon in the front end's icon
    /// catalog.
    pub icon: &'static str,
    /// The colour.
    pub tone: Tone,
    /// Shows them. Its arguments have the path of the file as `file`.
    pub command: CommandId,
}

impl FileCount {
    /// The count in words, such as `2 comments`.
    pub fn words(&self) -> String {
        crate::counted(self.count, self.what)
    }
}

/// A button at the right end of a tree row. Pressing it selects the row and
/// runs the command, which acts on the selected row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowAction {
    /// The command it runs.
    pub command: CommandId,
    /// Arguments passed to the command; `None` runs it without any.
    pub args: Option<Value>,
    /// The file name, without extension, of an icon in the front end's icon
    /// catalog.
    pub icon: &'static str,
    /// What it does, for its tooltip.
    pub title: &'static str,
}

/// What a row that shows a line of a file has besides the text of the line, its
/// label.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodeLine {
    /// The number of the line, counted from 1.
    pub number: usize,
    /// The parts of the label that the row is about, in their order.
    pub marks: Vec<CodeMark>,
    /// Whether the marked parts are not in the file, but tell more about it. Such a
    /// line is shown whole, on several rows if need be.
    pub is_annotated: bool,
}

/// A part of a line of code that stands out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeMark {
    /// Its bytes in the text of the row.
    pub range: Range<usize>,
    /// The text that is to take its place, which is shown behind it.
    pub replacement: Option<String>,
}

/// A node of a [`TreeModel`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TreeNode {
    /// Stable id, unique within the tree. Used for events and automation.
    pub id: String,
    /// Text shown for the node.
    pub label: String,
    /// More about the item, shown after the label in a quieter colour, such
    /// as the folder of a file.
    pub detail: Option<String>,
    /// The name of the item in full, for tooltips and accessibility, when
    /// the label is only a part of it.
    pub title: Option<String>,
    /// Set for a row that shows a line of a file, in the font of the editor.
    pub code: Option<CodeLine>,
    /// The state of the item, which stays visible when the label is shortened.
    pub mark: Option<RowMark>,
    /// The most severe diagnostic of the item and of the rows below it.
    pub severity: Option<Severity>,
    /// The state of the row's checkbox, if it has one. Pressing it reports
    /// [`ViewEvent::TreeCheck`].
    pub check: Option<Staged>,
    /// Buttons shown while the row is selected or pointed at.
    pub actions: Vec<RowAction>,
    /// Whether one press on the row shows its item already, which is reported
    /// as [`ViewEvent::TreePreview`].
    pub previews: bool,
    /// Kind to show beside the label, if this tree uses icons.
    pub kind: Option<RowKind>,
    /// Child nodes in display order; empty for a leaf.
    pub children: Vec<TreeNode>,
    /// Whether the row toggles its children instead of activating the item.
    pub is_folder: bool,
    /// Whether the children are visible, including under selectable rows.
    pub expanded: bool,
}

impl TreeNode {
    /// A row without children.
    pub fn leaf(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            ..Self::default()
        }
    }

    /// A row that shows and hides `children`.
    pub fn folder(
        id: impl Into<String>,
        label: impl Into<String>,
        expanded: bool,
        children: Vec<Self>,
    ) -> Self {
        Self {
            children,
            is_folder: true,
            expanded,
            ..Self::leaf(id, label)
        }
    }

    /// The row with the icon of `kind`.
    #[must_use]
    pub fn of_kind(self, kind: RowKind) -> Self {
        Self {
            kind: Some(kind),
            ..self
        }
    }

    /// The row with `detail` after its label.
    #[must_use]
    pub fn with_detail(self, detail: impl Into<String>) -> Self {
        Self {
            detail: Some(detail.into()),
            ..self
        }
    }

    /// The mark, the severity and the state of a run in words, such as
    /// `[Modified] [error]`; empty without any.
    pub fn state(&self) -> String {
        let run = match self.kind {
            Some(RowKind::Run(state)) => Some(state.label()),
            _ => None,
        };
        let words = [
            self.mark.map(|mark| mark.meaning),
            self.severity.map(Severity::label),
            run,
        ];
        let words: Vec<_> = (words.into_iter().flatten())
            .filter(|word| !word.is_empty())
            .map(|word| format!("[{word}]"))
            .collect();
        words.join(" ")
    }

    /// The full row text for tooltips and accessibility.
    pub fn display_label(&self) -> String {
        let mut name = self.title.as_ref().unwrap_or(&self.label).clone();
        if let Some(code) = &self.code {
            name = format!("{}: {name}", code.number);
        }
        let state = self.state();
        if state.is_empty() {
            name
        } else {
            format!("{name} {state}")
        }
    }
}

/// The place in the editor that a tree's selected node stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Followed {
    /// The caret of the active source.
    Caret(TextPoint),
    /// The active document, at this count of [`Shell::document_activations`].
    Document(u64),
    /// Nothing in the editor: only another selected node is brought into view.
    Nothing,
}

/// Content of a tree view: folders and leaves.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TreeModel {
    /// Top-level nodes in display order.
    pub roots: Vec<TreeNode>,
    /// Id of the selected node, if any.
    pub selected: Option<String>,
    /// What the selected node follows, in a tree that follows the editor. The
    /// node is scrolled into view whenever this or the selection changes, and
    /// when the editor returns from a place without a node.
    pub follows: Option<Followed>,
    /// Whether nodes may be missing that are still being read, while the user
    /// looks for one.
    pub busy: bool,
    /// Whether the pointer can carry the nodes of files and folders into another
    /// folder, which reports [`ViewEvent::TreeMove`].
    pub moves_files: bool,
    /// Shown instead of an empty tree.
    pub empty_hint: String,
    /// Controls above the tree that decide what it lists.
    pub bar: Option<BarModel>,
    /// A single-line field above the tree. Pressing Enter in it reports
    /// [`ViewEvent::InputSubmitted`]. Only shown in docked and dialog views.
    pub input: Option<InputModel>,
    /// Buttons below the tree. They send [`ViewEvent::InputAction`] without a
    /// text.
    pub actions: Vec<InputAction>,
}

/// A text field whose content is submitted with Enter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputModel {
    /// Text the field starts with when first shown or its revision changes.
    pub initial_text: String,
    /// Changing the revision replaces the draft with the initial text.
    pub revision: u64,
    /// Text shown while the field is empty.
    pub placeholder: String,
    /// Whether the text may have several lines. Enter then starts a line, and
    /// Ctrl+Enter submits.
    pub multi_line: bool,
    /// Empties the field after a submission the view accepted, so typed
    /// values such as secrets do not stay visible. A refused submission
    /// keeps the text for correcting it.
    pub clear_on_submit: bool,
    /// Buttons that submit the current draft with a distinct action.
    pub actions: Vec<InputAction>,
    /// Optional target shown even when the field contains a draft.
    pub caption: Option<String>,
}

/// A button of a view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputAction {
    /// Identifies the button in the submitted event.
    pub id: &'static str,
    /// Text on the button.
    pub label: String,
    /// Whether the button can be pressed.
    pub enabled: bool,
}

impl TreeModel {
    /// Visible nodes in display order with their depth, honouring `expanded`.
    pub fn visible(&self) -> Vec<(usize, &TreeNode)> {
        fn walk<'a>(nodes: &'a [TreeNode], depth: usize, out: &mut Vec<(usize, &'a TreeNode)>) {
            for node in nodes {
                out.push((depth, node));
                if node.expanded {
                    walk(&node.children, depth + 1, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.roots, 0, &mut out);
        out
    }

    /// The same nodes and depths as [`Self::visible`], taken out of the model.
    /// They come without the nodes below them.
    pub fn into_visible(self) -> Vec<(usize, TreeNode)> {
        fn walk(nodes: Vec<TreeNode>, depth: usize, out: &mut Vec<(usize, TreeNode)>) {
            for mut node in nodes {
                let below = std::mem::take(&mut node.children);
                let expanded = node.expanded;
                out.push((depth, node));
                if expanded {
                    walk(below, depth + 1, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(self.roots, 0, &mut out);
        out
    }

    /// Takes the nodes whose label has `typed` in it, in whatever case, and the
    /// nodes that lead to them, out of the model with their depth. Closed folders
    /// are searched, too. They come without the nodes below them, and are
    /// expanded if some of those follow.
    pub fn into_narrowed(self, typed: &str) -> Vec<(usize, TreeNode)> {
        fn walk(nodes: Vec<TreeNode>, depth: usize, typed: &str, out: &mut Vec<(usize, TreeNode)>) {
            for mut node in nodes {
                let below = std::mem::take(&mut node.children);
                let is_match = typed_letters(&node.label, typed).is_some();
                let at = out.len();
                out.push((depth, node));
                walk(below, depth + 1, typed, out);
                let leads_on = out.len() > at + 1;
                if leads_on || is_match {
                    out[at].1.expanded = leads_on;
                } else {
                    out.truncate(at);
                }
            }
        }
        let mut out = Vec::new();
        walk(self.roots, 0, typed, &mut out);
        out
    }
}

/// The nodes that lead to the node `id` below `nodes`, outermost first, and then
/// that node. Empty without such a node.
pub fn nodes_to<'a>(nodes: &'a [TreeNode], id: &str) -> Vec<&'a TreeNode> {
    fn walk<'a>(nodes: &'a [TreeNode], id: &str, route: &mut Vec<&'a TreeNode>) -> bool {
        nodes.iter().any(|node| {
            route.push(node);
            let found = node.id == id || walk(&node.children, id, route);
            if !found {
                route.pop();
            }
            found
        })
    }
    let mut route = Vec::new();
    walk(nodes, id, &mut route);
    route
}

/// The positions of the characters of `label` that read like `typed`, in
/// whatever case, where that is first the case.
pub fn typed_letters(label: &str, typed: &str) -> Option<Range<usize>> {
    let same = |a: char, b: char| a == b || a.to_lowercase().eq(b.to_lowercase());
    let start = label.char_indices().position(|(at, _)| {
        let mut letters = label[at..].chars();
        (typed.chars()).all(|typed| letters.next().is_some_and(|letter| same(letter, typed)))
    })?;
    Some(start..start + typed.chars().count())
}

/// A column of a [`TableModel`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TableColumn {
    /// Header text of the column.
    pub title: String,
    /// Width in logical pixels, or `None` to take the remaining space.
    pub width: Option<f32>,
    /// Whether a cell that does not fit keeps its end, as the name of a file
    /// after its folders.
    pub keeps_end: bool,
}

impl TableColumn {
    /// A column of `width`, or one that takes the space the others leave.
    pub fn new(title: &str, width: Option<f32>) -> Self {
        Self {
            title: title.to_owned(),
            width,
            keeps_end: false,
        }
    }

    /// Cuts a cell that does not fit at its start, for paths.
    pub fn keeping_end(mut self) -> Self {
        self.keeps_end = true;
        self
    }
}

/// A row of a [`TableModel`]: one cell per column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableRow {
    /// Cell texts, one per column.
    pub cells: Vec<String>,
    /// Emphasis of the row.
    pub tone: Tone,
    /// Kind to show beside the first cell's label, if this row uses an icon.
    pub kind: Option<RowKind>,
}

/// A text filter shown above a table and owned by the provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterModel {
    /// Current filter text.
    pub text: String,
    /// Text shown while the filter is empty.
    pub placeholder: String,
}

/// Content of a table view, with an optional filter field.
#[derive(Clone, Debug, PartialEq)]
pub struct TableModel {
    /// Columns, left to right.
    pub columns: Vec<TableColumn>,
    /// Rows in display order, shared so views can be compared cheaply.
    pub rows: Rc<Vec<TableRow>>,
    /// Index into `rows` of the selected row, if any.
    pub selected: Option<usize>,
    /// The filter field above the table; `None` shows no field.
    pub filter: Option<FilterModel>,
    /// One-line description of what is shown, e.g. `12 of 340 records`.
    pub summary: String,
}

/// Content of a read-only text view, such as the Output. The view follows new
/// lines while the end of the text is in sight.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextModel {
    /// The lines in display order.
    pub lines: TextLog,
    /// Lines after these that can still change, such as a prompt.
    pub unfinished: Vec<TextLine>,
    /// Shown instead of an empty text.
    pub empty_hint: String,
    /// A line shown above the text that does not scroll, such as the state
    /// of a running task.
    pub header: Option<TextLine>,
    /// Where the files are that the text names. The user can go to a place in
    /// one of them, such as `src/main.rs:12:5`, which is reported as
    /// [`ViewEvent::OpenPlace`]. Without a folder, places are ordinary text.
    /// Addresses of web pages always lead to the browser.
    pub folder: Option<PathBuf>,
}

/// Initial text, optional editing session and navigation for a source document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceModel {
    /// The document text when it was opened.
    pub text: Arc<str>,
    /// Present only when the provider accepts edits and saves for this document.
    pub editing: Option<crate::document_session::DocumentSession>,
    /// Where the cursor was last asked to go.
    pub reveal: Option<Reveal>,
    /// Status message shown with the document; empty for none.
    pub message: String,
    /// What the user can do about a file that cannot be shown, as `message` explains.
    /// Empty while there is a text.
    pub actions: Vec<InputAction>,
    /// Language used for highlighting and editing rules. `None` shows plain text.
    pub language: Option<&'static str>,
    /// The font and indentation the editor uses.
    pub style: SourceStyle,
}

/// Where the indentation of a source document comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum IndentationOrigin {
    /// The editor settings.
    #[default]
    Settings,
    /// The convention for files of the document's language.
    Language,
    /// An `.editorconfig` file that applies to the document.
    EditorConfig,
    /// The `rustfmt.toml` or `.rustfmt.toml` file of the document's package.
    Rustfmt,
}

impl IndentationOrigin {
    /// The file or setting that decided, e.g. `.editorconfig`.
    pub fn label(self) -> &'static str {
        match self {
            IndentationOrigin::Settings => "settings",
            IndentationOrigin::Language => "language",
            IndentationOrigin::EditorConfig => ".editorconfig",
            IndentationOrigin::Rustfmt => "rustfmt.toml",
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

/// How the editor draws one source document, and what its keys add.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceStyle {
    /// Font family of the text; empty uses the theme's monospace font.
    pub font_family: String,
    /// Font size in pixels.
    pub font_size: u32,
    /// Indentation the editor inserts.
    pub indentation: Indentation,
    /// Whether a line that is too long goes on in the next row.
    pub soft_wrap: bool,
    /// Whether spaces and tabs have marks.
    pub whitespace: bool,
    /// Whether every level of indentation has a line.
    pub indent_guides: bool,
    /// Whether a line above the text says where the file and the caret are.
    pub breadcrumbs: bool,
    /// Whether Enter in a comment starts the next line of it.
    pub continue_comments: bool,
}

impl Default for SourceStyle {
    fn default() -> Self {
        Self {
            font_family: String::new(),
            font_size: 13,
            indentation: Indentation::default(),
            soft_wrap: false,
            whitespace: false,
            indent_guides: true,
            breadcrumbs: true,
            continue_comments: true,
        }
    }
}

/// Content of a name/value list, such as a record's fields.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PropertyModel {
    /// Name and value pairs in display order.
    pub rows: Vec<(String, String)>,
    /// Shown instead of an empty list.
    pub empty_hint: String,
}

/// Formatted text, such as the documentation of an item.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MarkdownModel {
    /// A line above the text that stays in place while the text scrolls.
    pub header: Option<TextLine>,
    /// What a compiler printed, shown above the text as in a terminal.
    pub report: Rc<[TextLine]>,
    /// The text as Markdown. A link in it that the user follows is reported as
    /// [`ViewEvent::OpenLink`]. Images are not loaded.
    pub text: Rc<str>,
    /// Shown instead of an empty text.
    pub empty_hint: String,
}

/// A row of a [`ChooserModel`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChooserRow {
    /// What the row offers, such as the name of a file.
    pub label: String,
    /// Positions of the label's characters that match the typed text, in order.
    pub letters: Vec<usize>,
    /// More about it, such as the folder of a file. Follows the label.
    pub note: String,
    /// Positions of the note's characters that match the typed text, in order.
    pub note_letters: Vec<usize>,
    /// Where it belongs, such as its project. Stands at the end of the row.
    pub detail: String,
    /// Kind to show before the label, if this row uses an icon.
    pub kind: Option<RowKind>,
    /// Emphasis of the row.
    pub tone: Tone,
}

/// A text for the field of a [`ChooserModel`], which the user can change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Typed {
    /// Another number than before puts the text into the field.
    pub change: u64,
    /// The text.
    pub text: String,
}

/// A command that a [`ChooserModel`] offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChooserCommand {
    /// Text on its button.
    pub label: String,
    /// Runs without arguments. If it can be on and off, the button shows which.
    pub command: CommandId,
}

/// A list over the window that is narrowed by typing. Only for views at
/// [`crate::ViewLocation::Dialog`].
///
/// The list opens without any text, unless the model gives one. What is typed is reported as
/// [`ViewEvent::FilterChanged`]. A row that is clicked, or highlighted when
/// Enter is pressed, is reported as [`ViewEvent::RowActivate`]. If Enter is
/// pressed while there is no row or the rows are not up to date, the typed text
/// is reported as [`ViewEvent::InputSubmitted`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChooserModel {
    /// Shown while nothing is typed.
    pub placeholder: String,
    /// What the module puts into the field, if it does so.
    pub typed: Option<Typed>,
    /// The rows in display order, shared so that they can be compared cheaply.
    pub rows: Rc<Vec<ChooserRow>>,
    /// Whether the rows do not answer the typed text yet.
    pub busy: bool,
    /// Shown instead of the rows if there are none.
    pub empty_hint: String,
    /// One line below the list, such as how much was found.
    pub summary: String,
    /// Offered below the list. Their shortcuts work while it is open.
    pub commands: Vec<ChooserCommand>,
    /// What Enter does with a row, unless it opens it.
    pub action: Option<&'static str>,
}

/// What a view or document shows.
#[derive(Clone, Debug, PartialEq)]
pub enum ViewContent {
    /// A plugin-owned model rendered by a registered front-end adapter.
    Native(crate::NativeValue),
    /// A checked set of file changes awaiting Apply or Cancel.
    EditPreview(Vec<crate::workspace_edit::PreviewFile>),
    /// A tree of folders and leaves.
    Tree(TreeModel),
    /// Such a tree with a form about its selected node beside it.
    TreeForm(TreeModel, FormModel),
    /// Such a tree with the text about its selected node beside it, or below it
    /// in a narrow place.
    TreeText(TreeModel, TextModel),
    /// The same with formatted text.
    TreeMarkdown(TreeModel, MarkdownModel),
    /// A table with an optional filter.
    Table(TableModel),
    /// A row-selectable table with component-provided pointer and keyboard navigation.
    ComponentTable(TableModel),
    /// Such a table with the text about its selected row beside it, or below it
    /// in a narrow place.
    TableText(TableModel, MarkdownModel),
    /// A scrolling text view with an optional expression or command field.
    InputText(TextModel, Option<InputModel>),
    /// Instructions and status lines above a single-line submission field.
    InputForm(Vec<TextLine>, InputModel),
    /// Read-only lines of text.
    Text(TextModel),
    /// Formatted text that can be selected and copied.
    Markdown(MarkdownModel),
    /// An editable or read-only source document.
    Source(SourceModel),
    /// A list of name and value pairs.
    Properties(PropertyModel),
    /// Changed files, each open for editing beside its old text.
    Review(Rc<crate::review::ReviewModel>),
    /// A list over the window that is narrowed by typing.
    Chooser(ChooserModel),
}

impl ViewContent {
    /// The tree in the content, if there is one.
    pub fn into_tree(self) -> Option<TreeModel> {
        match self {
            Self::Tree(tree)
            | Self::TreeForm(tree, _)
            | Self::TreeText(tree, _)
            | Self::TreeMarkdown(tree, _) => Some(tree),
            _ => None,
        }
    }
}

/// One name or change offered at the caret.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceChoice {
    /// The name, or what the change does.
    pub label: String,
    /// Positions of the label's characters that match the typed name, in order.
    pub letters: Vec<usize>,
    /// More about the name, such as what it imports. Follows the label.
    pub note: String,
    /// What the name is, such as its type. Stands at the end of the row.
    pub detail: String,
    /// What the name stands for in the program.
    pub kind: Option<NameKind>,
    /// Whether the name should no longer be used.
    pub deprecated: bool,
}

impl From<String> for SourceChoice {
    fn from(label: String) -> Self {
        Self {
            label,
            ..Self::default()
        }
    }
}

/// Transient choices anchored to the caret of a source editor.
#[derive(Debug)]
pub struct SourceChoices {
    /// Accessible label describing what the list offers.
    pub title: &'static str,
    /// View that handles interaction with the choices.
    pub owner: crate::ViewId,
    /// Document whose editor owns the list.
    pub document: crate::DocumentId,
    /// Text revision for which the choices are current.
    pub revision: u64,
    /// Caret position for which the choices are current.
    pub point: TextPoint,
    /// Nonempty selection at that caret, in UTF-8 bytes.
    pub selection: Option<Range<usize>>,
    /// UTF-8 offset where the typed name starts. The list opens there, or at
    /// the caret if it is not about a name.
    pub start: Option<usize>,
    /// Identifies the row contents so a click from an older frame is ignored.
    pub presentation: u64,
    /// The choices in display order. Empty while waiting for a reply.
    pub rows: Vec<SourceChoice>,
    /// Shown instead of the rows if there are none. Nothing is shown without it.
    pub empty_hint: String,
    /// Index of the selected row, if any.
    pub selected: Option<usize>,
    /// What is known about the selected row, as Markdown.
    pub description: Rc<str>,
    /// Acceptance is waiting for edits from the provider.
    pub applying: bool,
}

impl SourceChoices {
    /// Whether these choices still belong to the given document and editor state.
    pub fn matches_session(&self, document: crate::DocumentId, session: &DocumentSession) -> bool {
        self.document == document
            && self.revision == session.revision()
            && self.point == session.cursor()
            && self.selection == session.selection().filter(|range| !range.is_empty())
    }
}

/// Input dispatched to the owner of the source choices.
#[derive(Clone, Debug, PartialEq)]
pub enum SourceChoiceEvent {
    /// The active document, text, caret or selection changed.
    Refresh,
    /// Move the selection down by this many rows, or up if it is negative.
    Move(isize),
    /// Accept a row from the given presentation.
    Accept {
        /// The presentation the row was shown in; a stale one is ignored.
        presentation: u64,
        /// Index of the row within that presentation.
        row: usize,
    },
    /// Close the choices and invalidate any pending answer.
    Dismiss,
}

impl From<SourceChoiceEvent> for ViewEvent {
    fn from(event: SourceChoiceEvent) -> Self {
        Self::Native(crate::NativeValue::new(event))
    }
}

/// A user interaction with a view, reported by the workbench.
#[derive(Clone, Debug, PartialEq)]
pub enum ViewEvent {
    /// Moves a source document's cursor to a place and scrolls it into view.
    Reveal(TextPoint),
    /// The user navigates to a source document: a provider that keeps a
    /// navigation history remembers where the user was, then moves the cursor
    /// like [`Self::Reveal`]. Without a point the place is not known yet and
    /// the cursor stays.
    Jump(Option<TextPoint>),
    /// An interaction interpreted by the owning plugin.
    Native(crate::NativeValue),
    /// A tree node was selected (single click or keyboard).
    TreeSelect(String),
    /// A tree leaf was opened (double click or Enter).
    TreeActivate(String),
    /// The item of the row with this id is to be shown for a look, while the
    /// keyboard stays in the tree.
    TreePreview(String),
    /// A tree folder was expanded or collapsed.
    TreeToggle(String),
    /// The checkbox of a tree row was pressed.
    TreeCheck(String),
    /// What the user types to find a row of a tree changed; without any text they
    /// stopped looking. Until then a provider that reads nodes only when their
    /// folder opens has to offer those in closed folders, too.
    TreeSearch(String),
    /// The pointer let go of a tree node on a folder.
    TreeMove {
        /// The id of the node.
        node: String,
        /// The id of the folder.
        into: String,
    },
    /// A link in formatted text was followed; this is its address.
    OpenLink(String),
    /// The user chose a place in a file that the lines of text name.
    OpenPlace(PathBuf, TextPoint),
    /// A table row was selected.
    RowSelect(usize),
    /// A table row was opened (double click or Enter).
    RowActivate(usize),
    /// The text of the view's filter changed.
    FilterChanged(String),
    /// Enter was pressed in the view's input field, with this text.
    InputSubmitted(String),
    /// The draft changed in an input that offers submission buttons.
    InputEdited(String),
    /// The user gave the field of a form with this id a new value.
    FieldChanged(String, FieldInput),
    /// A button of the view was pressed.
    InputAction {
        /// Id of the button that was pressed.
        action: String,
        /// The text in the input beside the button, if there is one.
        text: String,
    },
}

/// Why a document cannot close. Only unsaved edits permit explicit discard.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CloseError {
    /// A monotonically increasing edit revision, including undo and redo.
    /// Change it whenever the work that would be discarded changes.
    #[error("Unsaved changes: save or confirm discard before closing")]
    Unsaved {
        /// Edit revision at which closing was refused.
        revision: u64,
    },
    /// Work that must finish or be resolved before closing; never bypassed by discard.
    #[error("{0}")]
    Blocked(String),
}

/// Supplies the content of a docked view or a document and handles its events.
pub trait ViewProvider {
    /// Rejects closure while owned work would be lost or a write is still running.
    fn can_close(&self) -> Result<(), crate::CloseError> {
        Ok(())
    }

    /// Whether the content is a [`ViewContent::Review`], which the review
    /// commands act on.
    fn is_review(&self) -> bool {
        false
    }

    /// Whether the document shows the working file at `path` as a part of
    /// itself, open for editing. A jump to a place in that file then stays in
    /// this document.
    fn shows_file(&self, _path: &std::path::Path) -> bool {
        false
    }

    /// What to show now. Called for every frame the view is visible in, so it
    /// must be cheap; `shell` tells which document is active.
    fn content(&self, shell: &Shell) -> ViewContent;

    /// Reacts to a user interaction. Requests queued on the shell run after
    /// this returns; an error is shown and discards them. Ignores all events
    /// unless overridden.
    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let _ = (event, cx);
        Ok(())
    }

    /// Accepts native source edits. Providers that only use snapshots receive
    /// the final text via the regular source event.
    fn source_edits(
        &self,
        edits: &[crate::document_session::SourceEdit],
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        if let Some(last) = edits.last() {
            self.handle(
                crate::document_session::SourceEvent::Edited(last.text.clone()).into(),
                cx,
            )?;
        }
        Ok(())
    }

    /// The editing session of a document. The platform keeps its unsaved text
    /// for crash recovery and, after a restore, keeps the recovered text stored
    /// until this session reports it accepted. `None` while loading or for
    /// documents that cannot be edited.
    fn session(&self) -> Option<crate::document_session::DocumentSession> {
        None
    }

    /// Supplies the source and cursor for analysis, including read-only sources.
    fn analysis_session(&self) -> Option<crate::document_session::DocumentSession> {
        self.session()
    }

    /// The identity captured at open or from the latest disk update. This must not perform I/O.
    fn file_identity(&self) -> Option<crate::document_file::FileIdentity> {
        self.session().and_then(|session| session.file_identity())
    }

    /// Whether a document's content has loaded: `None` while it is still
    /// loading, `Some(Err(reason))` when it could not be loaded. A document
    /// reopened from the last session that fails to load is closed and named
    /// in the Output. The default is loaded.
    fn loaded(&self) -> Option<Result<(), String>> {
        Some(Ok(()))
    }

    /// Whether this document should reopen with the session.
    fn reopen_with_session(&self) -> bool {
        true
    }

    /// Extra state to persist across restarts for a document that reopens.
    fn persisted_state(&self) -> Option<Value> {
        None
    }

    /// Restores what [`Self::persisted_state`] returned. Must tolerate any
    /// value: persisted state may come from an older or newer version.
    fn restore_state(&self, state: &Value) {
        let _ = state;
    }

    /// Data handed to process plugins when a command runs on this document,
    /// limited to `max_rows` rows.
    fn export(&self, max_rows: usize) -> Option<Value> {
        let _ = max_rows;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(id: &str) -> TreeNode {
        TreeNode::leaf(id, id)
    }

    fn folder(id: &str, expanded: bool, children: Vec<TreeNode>) -> TreeNode {
        TreeNode::folder(id, id, expanded, children)
    }

    #[test]
    fn visible_nodes_skip_children_of_collapsed_folders() {
        let model = TreeModel {
            roots: vec![
                folder(
                    "open",
                    true,
                    vec![leaf("a"), folder("closed", false, vec![leaf("hidden")])],
                ),
                TreeNode {
                    children: vec![leaf("c")],
                    expanded: true,
                    ..leaf("b")
                },
            ],
            ..Default::default()
        };
        let visible: Vec<(usize, &str)> = model
            .visible()
            .into_iter()
            .map(|(depth, node)| (depth, node.id.as_str()))
            .collect();
        assert_eq!(
            visible,
            [(0, "open"), (1, "a"), (1, "closed"), (0, "b"), (1, "c")]
        );
        let taken = model.clone().into_visible();
        let taken: Vec<_> = (taken.iter())
            .map(|(depth, node)| (*depth, node.id.as_str()))
            .collect();
        assert_eq!(taken, visible);
    }

    #[test]
    fn a_typed_text_finds_nodes_in_closed_folders_and_what_leads_to_them() {
        let model = TreeModel {
            roots: vec![
                folder(
                    "src",
                    true,
                    vec![
                        folder("Model", false, vec![leaf("tree.rs"), leaf("table.rs")]),
                        leaf("lib.rs"),
                    ],
                ),
                folder("models", true, vec![leaf("one")]),
            ],
            ..Default::default()
        };
        let found = |typed: &str| -> Vec<_> {
            (model.clone().into_narrowed(typed).into_iter())
                .map(|(depth, node)| (depth, node.id, node.expanded))
                .collect()
        };
        let row = |depth, id: &str, expanded| (depth, id.to_owned(), expanded);
        assert_eq!(
            found("TREE"),
            [
                row(0, "src", true),
                row(1, "Model", true),
                row(2, "tree.rs", false)
            ]
        );
        assert_eq!(
            found("model"),
            [
                row(0, "src", true),
                row(1, "Model", false),
                row(0, "models", false)
            ]
        );
        assert!(found("none").is_empty());

        let route = |id: &str| -> Vec<_> {
            let nodes = nodes_to(&model.roots, id).into_iter();
            nodes.map(|node| node.id.clone()).collect()
        };
        assert_eq!(route("tree.rs"), ["src", "Model", "tree.rs"]);
        assert_eq!(route("models"), ["models"]);
        assert!(route("none").is_empty());
        assert_eq!(typed_letters("Größe", "ÖSS"), None);
        assert_eq!(typed_letters("Größe", "ÖßE"), Some(2..5));
    }

    #[test]
    fn indentation_reads_as_a_status_line_item_with_its_origin() {
        let mut indentation = Indentation::default();
        assert_eq!(indentation.to_string(), "Spaces: 4 (settings)");
        indentation.tabs = true;
        indentation.width = 2;
        indentation.origin = IndentationOrigin::Rustfmt;
        assert_eq!(indentation.to_string(), "Tabs: 2 (rustfmt.toml)");
        indentation.origin = IndentationOrigin::EditorConfig;
        assert_eq!(indentation.to_string(), "Tabs: 2 (.editorconfig)");
        assert_eq!(SourceStyle::default().font_size, 13);
        assert!(SourceStyle::default().font_family.is_empty());
    }
}
