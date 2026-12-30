//! Source documents backed by the native editor's buffer, selection and undo history.
//!
//! The editor reports its cursor and selection to the document's editing session, for
//! commands that act on it, and underlines the diagnostics that the session
//! carries. Diagnostics are placed again after every edit, so their offsets
//! always fall inside the current text.
//!
//! The editor highlights a document with the Tree-sitter grammar named by its
//! model. It reparses only the edited region, within a short budget on the UI
//! thread and otherwise in the background, and discards a background result
//! whose text has since changed. Closing the document drops the editor and
//! with it the parser, its tree and any pending parse.

mod blanks;
mod crumbs;
mod definition;
mod exchange;
mod folds;
mod gutter;
mod keys;
mod mirror;
mod occurrences;
mod semantic;
mod tints;

pub(super) use exchange::{exchange, exchange_all};
pub(super) use folds::is_around;
pub(super) use keys::reading_keys;
pub(super) use mirror::{caret_in_view, keep_in_place, row_height, scroll_to_caret};
pub(super) use tints::signal;

use super::{
    find::{SearchBar, Searched},
    render::DocumentView,
    review::Dressing,
    *,
};
use gpui::component::{
    ActiveTheme as _, Rope, Sizable as _,
    highlighter::LanguageRegistry,
    input::{
        AutoClosingPair, Editor, EditorState, InputEditsEvent, OverviewRulerDecoration,
        OverviewRulerDecorationCollection, OverviewRulerLane, Position, RangeDecoration,
        RangeDecorationCollection, RangeDecorationStyle, RopeExt, SyntaxContext, TabSize,
        TextDecoration, TextDecorationCollection, language_config::LanguageConfig,
        set_language_config,
    },
};
use retrowork_platform::{
    DocumentId, EditorGroup, GroupId, Indentation, LineBreak, Reveal, Severity, SourceLanguages,
    SourceModel, TextPoint,
    brackets::{MAX_SCANNED_BYTES, matching_bracket},
    document_session::{
        Diagnostic, DocumentSession, ExternalChange, Occurrence, SemanticColor,
        SemanticHighlighting, SemanticKind, SourceEdit,
    },
};
use std::{cell::RefCell, cmp::Reverse, sync::Arc};

/// How long the caret stays in place before the modules are told.
const CARET_REST: Duration = Duration::from_millis(100);
/// The largest text that is compared with the one it takes the place of. With more
/// lines this would delay a frame.
const MOST_COMPARED: usize = 4 << 20;
/// The most lines of a problem that is underlined as a whole.
const UNDERLINED_LINES: usize = 3;

/// Where a view of a document is: in an editor group, as the front tab or as
/// one of the files of the review in front.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Place {
    pub(super) group: GroupId,
    /// The review that shows the document.
    pub(super) review: Option<DocumentId>,
}

/// Editor state retained only while its document remains open.
///
/// Each open source document has one editor that holds its undo history and
/// reports to its editing session. When both editor groups show the document,
/// the other group shows a mirror of it, an editor of the same type that has
/// no bar and takes no input of its own.
pub(super) struct SourceEditor {
    pub(super) input: Entity<EditorState>,
    /// The view that shows this editor.
    pub(super) place: Place,
    /// Find, Replace and Go to Line; `None` for a mirror.
    pub(super) bar: Option<SearchBar>,
    read_only: bool,
    text: Arc<str>,
    language: Option<&'static str>,
    match_brackets: bool,
    reveal: Option<Reveal>,
    /// The last place in the text that gave this editor the keyboard.
    entered_at: Option<Reveal>,
    /// The indentation the editor was last given.
    indentation: Option<Indentation>,
    /// The look that the editor was last given.
    look: Option<Look>,
    /// The text and the selection when the caret was last reported.
    reported: Option<(Rope, Range<usize>)>,
    /// How many session replacements the editor has shown.
    replacements: u64,
    /// The change of the theme after which the editor was coloured.
    theme: u32,
    /// The diagnostics in the editor, with the session revision they were placed
    /// for.
    diagnostics: Option<(Rc<[Diagnostic]>, u64)>,
    /// The lines under them. The component's own diagnostics would open a
    /// popover over the text wherever the pointer passes.
    underlines: Option<TextDecorationCollection>,
    /// The errors and warnings along the scroll bar.
    problems: Option<OverviewRulerDecorationCollection>,
    semantic: semantic::SemanticColors,
    folds: Rc<RefCell<folds::Folds>>,
    brackets: BracketMatch,
    /// What a tool left to fill in.
    blanks: Entity<blanks::Blanks>,
    /// The code around the caret.
    surroundings: crumbs::Surroundings,
    gutter: Option<gutter::SourceGutter>,
    /// The lines that plugins set apart, once there were any.
    tints: Option<tints::Tinted>,
    /// The marks of the name at the caret, once there were any.
    occurrences: Option<occurrences::Occurrences>,
    /// A scroll position given to the editor since it was last drawn. The
    /// component applies it only when it lays the editor out, and reports the
    /// old one until then.
    pending_scroll: Option<gpui::Point<Pixels>>,
    /// The carets and scrolling of the document's other views while no editor
    /// shows them; kept by the editor with the history.
    other_views: Vec<(Place, mirror::ViewState)>,
    /// What the review adds while it shows this editor.
    pub(super) dressing: Option<Dressing>,
    _subscriptions: Vec<Subscription>,
}

/// How an editor shows its text, besides the colours.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    font_size: u32,
    soft_wrap: bool,
    whitespace: bool,
    indent_guides: bool,
    /// Whether the line with the caret stands out only with the keyboard.
    quiet_caret: bool,
}

/// What a view draws around its editor, once the editor is up to date.
pub(super) struct SyncedSource {
    pub(super) input: Entity<EditorState>,
    /// Whether the view has the editor with the history.
    live: bool,
    /// Whether the document takes edits, though this view may not.
    editable: bool,
    /// Whether an operation keeps the text from being edited for now.
    protected: bool,
    /// Whether the file is too large for semantic colours.
    reduced: bool,
    /// The marks and buttons beside the text.
    gutter: Option<AnyElement>,
    /// What keeps the folds, except in a review, which hides lines itself.
    folds: Option<AnyElement>,
    /// Where the marked brackets are.
    brackets: String,
    /// Which lines are tinted.
    tints: String,
    /// Which places are marked for the name at the caret.
    occurrences: String,
}

/// What the status bar says about the text the user works on.
pub(super) struct CaretStatus {
    /// The line and column, and how much is selected.
    pub(super) place: String,
    /// The language as people write it.
    pub(super) language: String,
    pub(super) language_detail: String,
    pub(super) indentation: String,
    pub(super) indentation_detail: String,
    pub(super) line_break: LineBreak,
    pub(super) read_only: bool,
}

/// How people write the name of a language the editor knows as `name`.
fn language_title(name: &str) -> String {
    match name {
        "" | "text" => "Plain Text".to_owned(),
        "bash" => "Shell Script".to_owned(),
        "gitignore" => "Ignore List".to_owned(),
        "make" => "Makefile".to_owned(),
        "json" | "toml" | "yaml" | "html" | "xml" | "ini" | "css" | "sql" => name.to_uppercase(),
        _ => {
            let mut letters = name.chars();
            let first = letters.next().into_iter().flat_map(char::to_uppercase);
            first.chain(letters).collect()
        }
    }
}

/// Reports where the editor is pointing for commands that act on source.
pub(super) fn report_session_selection(
    platform: &Platform,
    id: DocumentId,
    state: &EditorState,
    cursor: TextPoint,
) {
    if let Some(session) =
        (platform.shell().document(id)).and_then(|document| document.provider.analysis_session())
    {
        session.set_selection(cursor, state.selected_range());
    }
}

fn report_selection(
    platform: &mut Platform,
    id: DocumentId,
    state: &EditorState,
    cursor: TextPoint,
) {
    report_session_selection(platform, id, state, cursor);
    platform.shell_mut().set_cursor(id, cursor);
}

/// Whether a bracket is just before or just after `cursor`.
fn next_to_bracket(text: &Rope, cursor: usize) -> bool {
    // Brackets are ASCII, so a byte of a longer character never matches.
    let bracket = |byte: Option<u8>| byte.is_some_and(|byte| b"()[]{}".contains(&byte));
    bracket(text.bytes_at(cursor).prev()) || bracket(text.bytes_at(cursor).next())
}

/// The brackets the editor marks as a pair, with what they were found for.
#[derive(Default)]
struct BracketMatch {
    marks: Option<RangeDecorationCollection>,
    /// The cursor the pair was found for; cleared when the text changes.
    cursor: Option<usize>,
    /// Byte offsets of the opening and closing bracket.
    pair: Option<(usize, usize)>,
}

impl Workbench {
    /// A new editor for document `id` at `place`. The editor with the
    /// history reports its edits and its caret to the document; a mirror only
    /// shows the text.
    fn new_source_editor(
        &mut self,
        id: DocumentId,
        place: Place,
        live: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SourceEditor {
        let input = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(true)
                .soft_wrap(false)
                // The component's search panel has no whole-word or
                // regular-expression option; the workbench's bar drives
                // its search engine instead and takes the shortcuts.
                .searchable(false)
        });
        let subscriptions = if live {
            vec![
                self.report_edits(id, &input, window, cx),
                self.report_caret(id, &input, window, cx),
                self.report_focus(id, &input, window, cx),
            ]
        } else {
            Vec::new()
        };
        SourceEditor {
            bar: live.then(|| SearchBar::new(Searched::Document(id), window, cx)),
            blanks: cx.new(|cx| blanks::Blanks::new(&input, cx)),
            surroundings: Default::default(),
            input,
            place,
            read_only: false,
            text: Arc::from(""),
            language: None,
            match_brackets: false,
            reveal: None,
            entered_at: None,
            indentation: None,
            look: None,
            reported: None,
            replacements: 0,
            theme: theme_changes(),
            diagnostics: None,
            underlines: None,
            problems: None,
            semantic: Default::default(),
            folds: Default::default(),
            brackets: BracketMatch::default(),
            gutter: None,
            tints: None,
            occurrences: None,
            pending_scroll: None,
            other_views: Vec::new(),
            dressing: None,
            _subscriptions: subscriptions,
        }
    }

    /// Sends each batch of edits in `input` to the session of document `id`
    /// and copies it into the document's mirror.
    fn report_edits(
        &mut self,
        id: DocumentId,
        input: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(
            input,
            window,
            move |this, _, event: &InputEditsEvent, window, cx| {
                if event.edits().is_empty() || this.shutdown.is_some() {
                    return;
                }
                if let Some(editor) = this.source_editors.get_mut(&id) {
                    editor.brackets.cursor = None;
                    editor.folds.borrow_mut().follow(event.edits());
                    if let [(edit, text)] = event.edits()
                        && edit.old_end_byte > edit.start_byte
                    {
                        let new = edit.start_byte..edit.new_end_byte;
                        editor.semantic.text_replaced(&new, text, cx);
                    }
                }
                if let Some(mirror) = this.mirrors.get_mut(&id) {
                    mirror.brackets.cursor = None;
                    mirror::mirror_edits(mirror, event.edits(), window, cx);
                }
                this.refresh_search(&Searched::Document(id), false, cx);
                let edits: Vec<_> = event
                    .edits()
                    .iter()
                    .map(|(edit, text)| SourceEdit {
                        old_range: edit.start_byte..edit.old_end_byte,
                        new_end: edit.new_end_byte,
                        text: text.clone(),
                    })
                    .collect();
                let _ = this.platform.source_edits(id, &edits);
                if this
                    .platform
                    .shell()
                    .source_choices()
                    .is_some_and(|list| list.document == id)
                    && let Some(editor) = this.source_editors.get(&id)
                {
                    let state = editor.input.read(cx);
                    report_selection(
                        &mut this.platform,
                        id,
                        state,
                        text_point_at(state.text(), state.cursor()),
                    );
                }
                this.after_change(window, cx);
            },
        )
    }

    /// Tells the shell which file of a review the user works in, when `input`
    /// takes the keyboard there.
    fn report_focus(
        &mut self,
        id: DocumentId,
        input: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        let focus = input.read(cx).focus_handle(cx);
        cx.on_focus(&focus, window, move |this, window, cx| {
            if this.shutdown.is_none() && this.use_held_document(id) {
                this.after_change(window, cx);
            }
        })
    }

    /// Lets commands act on the document `id` if its live editor is a part of a
    /// review. Returns whether it is.
    pub(super) fn use_held_document(&mut self, id: DocumentId) -> bool {
        let place = self.source_editors.get(&id).map(|editor| editor.place);
        let Some(host) = place.and_then(|place| place.review) else {
            return false;
        };
        self.platform.focus_held_document(host, Some(id));
        true
    }

    /// Reports where the caret of `input` is whenever it moves.
    fn report_caret(
        &mut self,
        id: DocumentId,
        input: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        let mut previous = None;
        cx.observe_in(input, window, move |this, input, window, cx| {
            let state = input.read(cx);
            let current = (
                state.selected_range(),
                state.is_selection_reversed(),
                state.scroll_offset(),
                state.focus_handle(cx).is_focused(window),
            );
            if previous.as_ref() != Some(&current) {
                let moved = previous.as_ref().is_none_or(|(at, ..)| *at != current.0);
                previous = Some(current);
                this.count_move(id, state);
                report_selection(
                    &mut this.platform,
                    id,
                    state,
                    text_point_at(state.text(), state.cursor()),
                );
                // A native edit may notify its new caret before the edit
                // batch reaches the session. Refresh from the edit handler
                // once the caret and session describe the same text.
                if this
                    .platform
                    .shell()
                    .source_choices()
                    .is_some_and(|list| list.document == id)
                    && this
                        .platform
                        .shell()
                        .document(id)
                        .and_then(|document| document.provider.analysis_session())
                        .is_some_and(|session| session.text() == *state.text())
                {
                    this.refresh_source_choices();
                }
                if moved {
                    this.follow_caret(window, cx);
                }
                cx.notify();
            }
        })
    }

    /// Whether `key` writes in the source editor that has the keyboard. That can move
    /// the caret alone: over a closing bracket that is there already, and with Tab to
    /// the next blank of a completion.
    pub(super) fn types_with(&self, key: &Keystroke, window: &Window, cx: &App) -> bool {
        let writes = (key.key_char.as_deref())
            .is_some_and(|text| !text.is_empty() && !text.contains(char::is_control));
        (writes || key.key == "tab")
            && key.modifiers.is_subset_of(&gpui::Modifiers::shift())
            && (self.source_editors.values())
                .any(|editor| editor.input.read(cx).focus_handle(cx).is_focused(window))
    }

    /// Counts it as a move by the user when the caret of the document `id` is at
    /// another place of the same text, unless a key that writes took it there.
    fn count_move(&mut self, id: DocumentId, state: &EditorState) {
        let Some(editor) = self.source_editors.get_mut(&id) else {
            return;
        };
        let (text, selected) = (state.text(), state.selected_range());
        let before = editor.reported.replace((text.clone(), selected.clone()));
        if !self.types
            && before.is_some_and(|(old, before)| before != selected && old == *text)
            && let Some(session) = (self.platform.shell().document(id))
                .and_then(|document| document.provider.analysis_session())
        {
            session.count_cursor_move();
        }
    }

    /// Tells the modules about the caret when it has not moved for a moment.
    fn follow_caret(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.caret_rest = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(CARET_REST).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.platform.caret_rested();
                this.after_change(window, cx);
            });
        }));
    }

    /// Brings the editor of `view` up to date with its document, whose content
    /// is `model`. The view has the editor with the history, unless that one is
    /// in another view; then it has the mirror.
    pub(super) fn sync_source(
        &mut self,
        view: &DocumentView,
        model: &SourceModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SyncedSource {
        let (place, id) = (view.place, view.document);
        let list_focus = self.list_with_keyboard(window, cx);
        let is_active =
            (self.platform.shell().active_document()).is_some_and(|active| active.id == id);
        let live = (self.source_editors.get(&id)).is_none_or(|editor| editor.place == place);
        let mut copied = None;
        if live && !self.source_editors.contains_key(&id) {
            let editor = self.new_source_editor(id, place, true, window, cx);
            self.source_editors.insert(id, editor);
        } else if !live
            && self
                .mirrors
                .get(&id)
                .is_none_or(|mirror| mirror.place != place)
        {
            let editor = self.new_source_editor(id, place, false, window, cx);
            let replaced = self.mirrors.insert(id, editor);
            // The view is where it was when it was last shown, and a new one
            // starts where the other view is.
            copied = (self.source_editors.get_mut(&id)).map(|live| {
                let view = (live.take_view(place)).unwrap_or_else(|| live.view_state(cx));
                (live.other_views)
                    .extend(replaced.map(|other| (other.place, other.view_state(cx))));
                view
            });
        }
        let editors = if live {
            &mut self.source_editors
        } else {
            &mut self.mirrors
        };
        let editor = editors.get_mut(&id).expect("the editor was created above");
        if editor.theme != theme_changes() {
            editor.theme = theme_changes();
            editor.recolor(cx);
        }
        if editor.indentation != Some(model.style.indentation) {
            let Indentation { width, tabs, .. } = model.style.indentation;
            editor.input.update(cx, |input, cx| {
                input.set_tab_size(
                    TabSize {
                        tab_size: width,
                        hard_tabs: tabs,
                    },
                    cx,
                )
            });
            editor.indentation = Some(model.style.indentation);
        }
        editor.show_look(&model.style, is_active, window, cx);
        if editor.language != model.language {
            let rules = model
                .language
                .and_then(|name| self.platform.services().get::<SourceLanguages>()?.get(name));
            editor.input.update(cx, |input, cx| {
                input.set_highlighter(model.language.unwrap_or_default(), cx)
            });
            editor.language = model.language;
            editor.match_brackets = rules.is_some_and(|rules| rules.match_brackets);
            editor.brackets.cursor = None;
        }
        if !Arc::ptr_eq(&editor.text, &model.text) {
            let view = (editor.input.read(cx).text().len() > 0).then(|| editor.view_state(cx));
            if view.is_none() || model.text.len() > MOST_COMPARED {
                let text: gpui::SharedString = match &model.editing {
                    Some(session) => session.text().to_string().into(),
                    None => Arc::clone(&model.text).into(),
                };
                (editor.input).update(cx, |input, cx| input.set_value(text, window, cx));
                editor.brackets.cursor = None;
                copied = copied.or(view);
            } else if live {
                // The file changed on disk. An undo brings the last text back, and
                // the mirror follows this edit.
                let text = (model.editing.as_ref())
                    .map_or_else(|| Rope::from(&*model.text), |session| session.text());
                editor.show_text(&text, None, None, window, cx);
                // One that comes with a place, such as a text that was not saved, is shown
                // like one that was just opened: from its first line, unless that place is
                // further below.
                if model.reveal.is_some() {
                    (editor.input).update(cx, |input, cx| input.set_scroll_y_f64(0., cx));
                }
            }
            editor.text = model.text.clone();
            editor.reveal = None;
            editor.replacements = model.editing.as_ref().map_or(0, |s| s.replacements());
        }
        if let Some(copied) = copied {
            editor.show_view(copied, cx);
        }
        // This frame lays the editor out, which applies a scroll position it
        // was given.
        editor.pending_scroll = None;
        // Only the active document takes the keyboard, in the group with the
        // focus, and never from a dialog.
        let shell = self.platform.shell();
        let focused = !self.dialog_open
            && shell.editor_groups().focused().id() == place.group
            && (shell.active_document()).is_some_and(|document| document.id == id);
        // The editor with the history shows where a command moved the caret.
        if !live {
            editor.reveal = model.reveal;
        }
        if editor.reveal != model.reveal {
            if let Some(reveal) = model.reveal {
                // The text can arrive long after the user went to a place in it. By then
                // something else may have the keyboard, and keeps it.
                let enters = focused && editor.entered_at.replace(reveal) != Some(reveal);
                editor.input.update(cx, |input, cx| {
                    let position = editor_position(reveal.point);
                    // The caret cannot go to a line that is folded away.
                    input.unfold_at(position, cx);
                    place_caret(input, position, enters, window, cx)
                });
                // A review scrolls the editors that it shows.
                if place.review.is_none() && !editor.shows_caret(cx) {
                    editor.reveal_caret(model.style.font_size, cx);
                }
                // Revealing the source moves the caret and focuses the editor
                // of the group with the focus. A table or tree must keep
                // receiving navigation keys.
                if let Some(focus) = list_focus {
                    focus.focus(window, cx);
                }
            }
            editor.reveal = model.reveal;
        }
        // The click left the keyboard with the window. While the source was
        // loading, the user may have given it to another control.
        if live && self.entered == Some(id) && model.editing.is_some() {
            self.entered = None;
            if self.focus.is_focused(window) {
                (editor.input).update(cx, |input, cx| input.focus(window, cx));
            }
        }
        let protected = model
            .editing
            .as_ref()
            .is_some_and(|session| session.edits_protected());
        let editable = model.editing.is_some() && !protected;
        let read_only = !editable || !live;
        if editor.read_only != read_only {
            editor.read_only = read_only;
            editor
                .input
                .update(cx, |input, cx| input.set_readonly(read_only, cx));
        }
        if let Some(bar) = &mut editor.bar {
            bar.set_editable(editable);
        }
        if let Some(session) = &model.editing {
            if live {
                editor.show_replacement(session, focused, window, cx);
            } else {
                // The mirror receives the replacement as an edit.
                editor.replacements = session.replacements();
            }
            editor.show_diagnostics(session, cx);
        }
        let semantic = self
            .platform
            .shell()
            .document(id)
            .and_then(|document| document.provider.analysis_session());
        (editor.semantic).show(&editor.input, semantic.as_ref(), cx);
        let tints = editor.show_tints(semantic.as_ref(), cx);
        let occurrences = editor.show_occurrences(semantic.as_ref(), cx);
        // A review shows the changes itself, and its texts have to stay level.
        let marked = model
            .editing
            .as_ref()
            .filter(|_| view.place.review.is_none());
        let clickable = self.platform.has_gutter_handlers();
        let gutter = match marked.map(|session| (session, session.gutter_marks())) {
            Some((session, marks)) if clickable || !marks.is_empty() => {
                let gutter = editor
                    .gutter
                    .get_or_insert_with(|| gutter::SourceGutter::new(&editor.input, cx));
                let actions = gutter::MarkAction::all(self.platform.contributions());
                gutter.show(marks, session.revision(), actions, &editor.input, cx);
                Some(gutter.controls(
                    view.clone(),
                    &editor.input,
                    &self.frame,
                    cx.weak_entity(),
                    clickable,
                    self.menu.is_none(),
                ))
            }
            _ => {
                if let Some(gutter) = editor.gutter.take() {
                    gutter.remove(cx);
                }
                None
            }
        };
        let folds = place.review.is_none().then(|| {
            let served = (semantic.as_ref())
                .filter(|session| session.text() == *editor.input.read(cx).text())
                .and_then(DocumentSession::folding_ranges);
            let languages = self.platform.services().get::<SourceLanguages>();
            let comment = (languages.zip(model.language))
                .and_then(|(languages, name)| languages.get(name))
                .filter(|language| language.line_comment_end.is_empty())
                .and_then(|language| language.line_comment);
            folds::keep(&editor.folds, served, comment, &editor.input).into_any_element()
        });
        let brackets = editor.show_brackets(cx);
        let input = editor.input.clone();
        // Observers of the editor are not told what changes while a frame is
        // drawn, such as the caret that goes to a place that was asked for.
        if live {
            let state = input.read(cx);
            let position = text_point_at(state.text(), state.cursor());
            let moved = self.platform.shell().cursor(id) != Some(position);
            self.count_move(id, state);
            report_selection(&mut self.platform, id, state, position);
            if moved {
                self.follow_caret(window, cx);
            }
        }
        SyncedSource {
            input,
            live,
            editable,
            protected,
            reduced: semantic
                .and_then(|session| session.semantic_highlighting())
                .is_some_and(|shown| matches!(shown, SemanticHighlighting::Reduced)),
            gutter,
            folds,
            brackets,
            tints,
            occurrences,
        }
    }

    /// The editor of `view` with the controls that lie over it. Its rows are
    /// `row_height` tall when given, and then start at its very top.
    pub(super) fn source_area(
        &mut self,
        view: &DocumentView,
        model: &SourceModel,
        source: &mut SyncedSource,
        row_height: Option<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (id, prefix) = (view.document, &view.prefix);
        let definition = self.definition_command(id);
        let input = source.input.clone();
        let state = input.read(cx);
        let cursor = state.cursor();
        if let Some(caret) = state.range_to_bounds(&(cursor..cursor)) {
            let caret = gpui::Bounds::new(caret.origin, gpui::size(px(2.), caret.size.height));
            Probe::new(format!("{prefix}.caret"), Role::Text, "Caret").record(
                &self.frame,
                caret,
                state.input_bounds(),
            );
        }
        let line = state.text().offset_to_point(cursor).row;
        let current: String = (state.text().slice_line(line).chars().take(4096)).collect();
        let focused = state.focus_handle(cx).is_focused(window);
        let gesture = (definition.as_ref())
            .is_some_and(|(_, available)| *available)
            .then(|| definition::affordance(&input, &self.frame, prefix));
        let area = div().relative().size_full().bg(source_surface());
        let mut area = keys::reading_keys(area, &input);
        if source.editable && source.live {
            if let Some(editor) = self.source_editors.get(&id) {
                area = blanks::blank_keys(area, &editor.blanks);
            }
            area = keys::writing_keys(area, &input);
            let languages = self.platform.services().get::<SourceLanguages>();
            let language =
                (languages.zip(model.language)).and_then(|(languages, name)| languages.get(name));
            if let Some(language) = language {
                area = keys::language_keys(area, &input, language, model.style.continue_comments);
            }
            area = keys::line_break_keys(area, &input);
        }
        area.when_some(definition, |div, (command, _)| {
            let input = input.clone();
            div.capture_any_mouse_down(cx.listener(move |this, event, window, cx| {
                this.follow_definition(id, &input, &command, event, window, cx);
            }))
            .on_modifiers_changed(|_, window, _| window.refresh())
        })
        .children(source.folds.take())
        .child(
            Editor::new(&input)
                .when_some(row_height, |editor, height| {
                    editor.xsmall().line_height(height)
                })
                .when(!model.style.font_family.is_empty(), |editor| {
                    editor.font_family(model.style.font_family.clone())
                })
                // The editor moves its cursor on a right-click and
                // then asks for a menu. The workbench shows the
                // contributed one; the empty one returned here
                // keeps the component's own menu hidden.
                .context_menu({
                    let owner = cx.weak_entity();
                    // The editor keeps this; a strong handle would
                    // keep the editor alive.
                    let input = input.downgrade();
                    move |empty, window, cx| {
                        if let Some(input) = input.upgrade() {
                            let _ = owner.update(cx, |this, cx| {
                                this.editor_right_clicked(id, &input, window, cx)
                            });
                        }
                        empty
                    }
                })
                .text_size(text_size(model.style.font_size))
                .readonly(!source.editable || !source.live)
                .appearance(false)
                .bordered(false)
                .h(gpui::relative(1.)),
        )
        .children(source.gutter.take())
        .children(gesture)
        .child(
            Probe::new(format!("{prefix}.source"), Role::TextField, "Source")
                .value(current)
                .focused(focused)
                .element(&self.frame),
        )
        .into_any_element()
    }

    /// The command that goes to the definition of a symbol in document `id`,
    /// and whether it can run now. `None` when the document has no symbols.
    fn definition_command(&self, id: DocumentId) -> Option<(CommandId, bool)> {
        let document = self.platform.shell().document(id)?;
        document.provider.analysis_session()?;
        let definition =
            (self.platform.services()).get::<retrowork_platform::SourceDefinition>()?;
        let available = (self.platform.command_disabled_reason(&definition.0, None)).is_none();
        Some((definition.0.clone(), available))
    }

    /// Draws the source of `view`, keeping its cursor, selection and
    /// scrolling independent of streaming output.
    pub(super) fn render_source(
        &mut self,
        view: DocumentView,
        model: SourceModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !model.actions.is_empty() {
            return self.render_refusal(&view, &model, cx);
        }
        let mut source = self.sync_source(&view, &model, window, cx);
        let area = self.source_area(&view, &model, &mut source, None, window, cx);
        let crumbs = self.render_crumbs(&view, &model, cx);
        let bar = self.source_bar(&view, window, cx);
        let notice = self.source_notice(&view, &model, &source);
        let state = self.source_state(&view, &model, &source, cx);
        let id = view.document;
        div()
            .flex()
            .flex_col()
            .size_full()
            .when(source.live, |div| {
                div.on_action(cx.listener(Self::on_escape(Searched::Document(id))))
            })
            .children(crumbs)
            .children(bar)
            .child(div().relative().flex_1().min_h_0().child(area).child(state))
            .children(notice)
            .into_any_element()
    }

    /// Why the file of `view` is not shown and what may help, in place of its text.
    fn render_refusal(
        &mut self,
        view: &DocumentView,
        model: &SourceModel,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // It was there while the file was read.
        self.source_editors.remove(&view.document);
        self.mirrors.remove(&view.document);
        let id = format!("{}.refusal", view.prefix);
        let reason = render::compact_paths(&model.message).into_owned();
        let target = ViewTarget::Document(view.document);
        let buttons = self.form_buttons(&id, &target, &model.actions, cx);
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .px_2()
            .text_center()
            .text_color(text_muted())
            .child(reason.clone())
            .children(buttons)
            .child(Probe::new(id, Role::Text, reason).element(&self.frame))
            .into_any_element()
    }

    /// The bar for Find, Replace or Go to Line of `view`, when it is open.
    pub(super) fn source_bar(
        &mut self,
        view: &DocumentView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let editor = (self.source_editors.get(&view.document))
            .filter(|editor| editor.place == view.place)?;
        let searched = Searched::Document(view.document);
        let bar = (editor.bar.as_ref()?).view(searched, editor.input.read(cx), cx)?;
        Some(Self::render_bar(&self.frame, &view.prefix, bar, window, cx).into_any_element())
    }

    /// What the status bar says about the source the user works on, if they
    /// work on one.
    pub(super) fn caret_status(&self, cx: &App) -> Option<CaretStatus> {
        /// Counting more characters than this would delay a frame.
        const MOST_COUNTED: usize = 100_000;
        let document = self.platform.shell().active_document()?;
        let editor = self.source_editors.get(&document.id)?;
        let state = editor.input.read(cx);
        let caret = text_point_at(state.text(), state.cursor());
        let mut place = format!("Ln {}, Col {}", caret.line, caret.column);
        let carets = state.selections().len();
        if carets > 1 {
            place.push_str(&format!(", {carets} carets"));
        }
        let selected = (state.selected_text().chars())
            .take(MOST_COUNTED + 1)
            .count();
        if selected > MOST_COUNTED {
            place.push_str(&format!(" (over {MOST_COUNTED} selected)"));
        } else if selected > 0 {
            place.push_str(&format!(" ({selected} selected)"));
        }
        let indentation = editor.indentation.unwrap_or_default();
        let kind = if indentation.tabs { "Tabs" } else { "Spaces" };
        let language = language_title(&state.language_name());
        let session = document.provider.analysis_session();
        let reduced = session
            .and_then(|session| session.semantic_highlighting())
            .is_some_and(|shown| matches!(shown, SemanticHighlighting::Reduced));
        Some(CaretStatus {
            place,
            language_detail: if reduced {
                format!("{language}: this file is too large for colours by meaning")
            } else {
                language.clone()
            },
            language,
            indentation: format!("{kind}: {}", indentation.width),
            indentation_detail: format!("Indentation: {indentation}"),
            line_break: LineBreak::of_rope(state.text()),
            read_only: document.provider.session().is_none(),
        })
    }

    /// A line below the source of `view` for what the user has to know about
    /// its file: that it could not be saved, that it changed on disk, or that it
    /// is no ordinary file. Nothing while all is well.
    fn source_notice(
        &self,
        view: &DocumentView,
        model: &SourceModel,
        source: &SyncedSource,
    ) -> Option<AnyElement> {
        let status = model.editing.as_ref().map(|session| session.status());
        let error = status.as_ref().and_then(|status| status.error.as_ref());
        let has_edits = status.as_ref().is_some_and(|status| status.dirty);
        let external = status.as_ref().and_then(|status| status.external.as_ref());
        let (text, severity) = if let Some(error) = error {
            (format!("Save failed: {error}"), Severity::Error)
        } else if source.protected {
            ("File update in progress".to_owned(), Severity::Note)
        } else if let Some(change) = external {
            let is_gone = *change == ExternalChange::Removed && !has_edits;
            let severity = if is_gone {
                Severity::Note
            } else {
                Severity::Warning
            };
            (change.message(has_edits), severity)
        } else if !model.message.is_empty() {
            (model.message.clone(), Severity::Note)
        } else {
            return None;
        };
        let id = format!("{}.notice", view.prefix);
        let shown = render::compact_paths(&text).into_owned();
        let notice = div()
            .id(eid(id.clone()))
            .relative()
            .flex_none()
            .h(px(STATUS_BAR_HEIGHT))
            .flex()
            .items_center()
            .gap_1p5()
            .px_2()
            .bg(chrome())
            .border_t_1()
            .border_color(border_light())
            .tooltip(render::probed_tooltip(
                text,
                format!("{id}.tooltip"),
                &self.frame,
            ))
            .children(render::severity_mark(
                severity,
                format!("{id}.severity"),
                &self.frame,
            ))
            .child(div().min_w_0().truncate().child(shown.clone()))
            .child(Probe::new(id, Role::Text, shown).element(&self.frame));
        Some(notice.into_any_element())
    }

    /// Records the state of the source of `view` for tests. What a user needs of
    /// it is in the status bar and in the notice.
    fn source_state(
        &self,
        view: &DocumentView,
        model: &SourceModel,
        source: &SyncedSource,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let prefix = &view.prefix;
        let state = source.input.read(cx);
        let position = text_point_at(state.text(), state.cursor());
        let selected = state.selected_text().chars().take(4096).collect::<String>();
        // One line per underlined diagnostic: severity, start and message.
        let diagnostics = model.editing.as_ref().map(DocumentSession::diagnostics);
        let diagnostics = (diagnostics.iter().flat_map(|shown| shown.iter()))
            .map(|entry| format!("{:?} {} {}", entry.severity, entry.start, entry.message))
            .collect::<Vec<_>>()
            .join("\n");
        let save = model.editing.as_ref().map(|session| session.status());
        let save_state = save.as_ref().map_or("Read-only".to_owned(), |status| {
            if source.protected {
                "File update in progress".to_owned()
            } else if status.saving {
                "Saving…".to_owned()
            } else if let Some(change) = &status.external {
                change.message(status.dirty)
            } else if status.dirty {
                "Modified".to_owned()
            } else {
                "Saved".to_owned()
            }
        });
        let save_error = save.as_ref().and_then(|status| status.error.as_deref());
        let save_state = if model.message.is_empty() {
            save_error.unwrap_or(&save_state)
        } else {
            &model.message
        };
        let language = state.language_name();
        let indentation = model.style.indentation;
        let kind = if indentation.tabs { "Tabs" } else { "Spaces" };
        let reduced = if source.reduced {
            " · Syntax only"
        } else {
            ""
        };
        let place = format!(
            "{save_state} · Ln {}, Col {} · {language} · {kind}: {}{reduced}",
            position.line, position.column, indentation.width
        );
        // What the editor laid out, not what was asked for.
        let font = format!(
            "{} {}px, rows {}px",
            if model.style.font_family.is_empty() {
                cx.theme().mono_font_family.to_string()
            } else {
                model.style.font_family.clone()
            },
            model.style.font_size,
            state.line_height().map_or(0., f32::from)
        );
        let fact = |name: &str, label: &str, value: String| {
            Probe::new(format!("{prefix}.{name}"), Role::Text, label)
                .value(value)
                .element(&self.frame)
        };
        let text = |name: &str, label: &str| {
            Probe::new(format!("{prefix}.{name}"), Role::Text, label).element(&self.frame)
        };
        div()
            .absolute()
            .bottom_0()
            .left_0()
            .right_0()
            .h(gpui::px(1.))
            .child(text("position", &place))
            .child(text("save-state", save_state))
            .child(fact("language", "Language", language.to_string()))
            .child(fact("indentation", "Indentation", indentation.to_string()))
            .child(fact("font", "Font", font))
            .child(fact("selection", "Selected text", selected))
            .child(fact("diagnostics", "Diagnostics", diagnostics))
            .child(fact(
                "brackets",
                "Matching brackets",
                source.brackets.clone(),
            ))
            .child(fact("tints", "Tinted lines", source.tints.clone()))
            .child(fact(
                "occurrences",
                "Marked occurrences",
                source.occurrences.clone(),
            ))
            .into_any_element()
    }
}

impl SourceEditor {
    /// Shows the lines that plugins set apart in the text of `session`, and
    /// returns them in words.
    fn show_tints(&mut self, session: Option<&DocumentSession>, cx: &mut App) -> String {
        let tints = session.map_or_else(Vec::new, DocumentSession::line_tints);
        if tints.is_empty() && self.tints.is_none() {
            return String::new();
        }
        let tinted = (self.tints).get_or_insert_with(|| tints::Tinted::new(&self.input, cx));
        tinted.show(tints, &self.input, cx);
        tinted.describe()
    }

    /// Marks where the name at the caret is mentioned in the text of `session`,
    /// and returns the first places in words.
    fn show_occurrences(&mut self, session: Option<&DocumentSession>, cx: &mut App) -> String {
        // The matches of a search are marked instead while its bar is open.
        let is_searching = self.bar.as_ref().is_some_and(SearchBar::is_searching);
        let places = (session.filter(|_| !is_searching)).and_then(DocumentSession::occurrences);
        if places.is_none() && self.occurrences.is_none() {
            return String::new();
        }
        let marks = (self.occurrences)
            .get_or_insert_with(|| occurrences::Occurrences::new(&self.input, cx));
        marks.show(places, cx);
        marks.describe(self.input.read(cx).text())
    }

    /// Marks the bracket at the cursor and its partner when enabled, and
    /// returns their `line:column` places, or an empty string when the cursor
    /// is not at a matched bracket. The pair is looked for again only after the
    /// cursor or the text moved.
    fn show_brackets(&mut self, cx: &mut Context<Workbench>) -> String {
        let state = self.input.read(cx);
        let cursor = state.cursor();
        if self.brackets.cursor != Some(cursor) {
            self.brackets.cursor = Some(cursor);
            let pair = match state.text() {
                // Nothing is copied unless a bracket is next to the cursor.
                text if self.match_brackets
                    && text.len() <= MAX_SCANNED_BYTES
                    && next_to_bracket(text, cursor) =>
                {
                    matching_bracket(&text.to_string(), cursor)
                }
                _ => None,
            };
            if pair != self.brackets.pair {
                self.brackets.pair = pair;
                self.mark_brackets(pair, cx);
            }
        }
        let Some((open, close)) = self.brackets.pair else {
            return String::new();
        };
        let text = self.input.read(cx).text();
        let place = |offset| {
            let position = text.offset_to_position(offset);
            format!("{}:{}", position.line + 1, position.character + 1)
        };
        format!("{} {}", place(open), place(close))
    }

    /// Chooses the colours again that nothing else compares with those of the
    /// theme.
    fn recolor(&mut self, cx: &mut App) {
        self.diagnostics = None;
        if self.brackets.pair.is_some() {
            self.mark_brackets(self.brackets.pair, cx);
        }
        if let Some(bar) = &mut self.bar {
            bar.mark(&self.input, cx);
        }
        if let Some(tints) = &self.tints {
            tints.recolor(&self.input, cx);
        }
    }

    /// Fills the background of the two brackets of `pair`, or clears the marks.
    fn mark_brackets(&mut self, pair: Option<(usize, usize)>, cx: &mut App) {
        let marks = self.brackets.marks.get_or_insert_with(|| {
            self.input.update(cx, |input, cx| {
                input.create_range_decorations_collection(Vec::new(), cx)
            })
        });
        let color = cx.theme().primary.opacity(0.35);
        let decorations = pair
            .into_iter()
            .flat_map(|(open, close)| [open, close])
            .map(|at| {
                RangeDecoration::new(at..at + 1)
                    .with_style(RangeDecorationStyle::Fill)
                    .with_color(color)
            })
            .collect();
        marks.set(decorations, cx);
    }

    /// Underlines the session's diagnostics and marks errors and warnings
    /// along the scroll bar, when they or the text changed since.
    fn show_diagnostics(&mut self, session: &DocumentSession, cx: &mut Context<Workbench>) {
        let current = (session.diagnostics(), session.revision());
        if (self.diagnostics.as_ref()).is_some_and(|(shown, revision)| {
            Rc::ptr_eq(shown, &current.0) && *revision == current.1
        }) {
            return;
        }
        let text = self.input.read(cx).text().clone();
        let mut places: Vec<_> = (current.0.iter())
            .map(|diagnostic| (diagnostic.severity, underlined(&text, diagnostic)))
            .collect();
        // Where some overlap, the last one is seen.
        places.sort_by_key(|(severity, _)| Reverse(*severity));
        let color = |severity| match severity {
            Severity::Error => crate::theme::tone(Tone::Error),
            Severity::Warning => crate::theme::tone(Tone::Warning),
            Severity::Note => crate::theme::tone(Tone::Info),
        };
        let lines = (places.iter())
            .map(|(severity, range)| {
                let line = gpui::UnderlineStyle {
                    thickness: gpui::px(1.),
                    color: Some(color(*severity).into()),
                    wavy: true,
                };
                let style = gpui::HighlightStyle {
                    underline: Some(line),
                    ..Default::default()
                };
                TextDecoration::new(range.clone(), style)
            })
            .collect();
        let marks = (places.into_iter())
            .filter(|(severity, _)| *severity != Severity::Note)
            .map(|(severity, range)| {
                OverviewRulerDecoration::new(range)
                    .with_lane(OverviewRulerLane::Right)
                    .with_color(color(severity).into())
            })
            .collect();
        let input = &self.input;
        self.underlines
            .get_or_insert_with(|| {
                input.update(cx, |input, cx| {
                    input.create_decorations_collection(Vec::new(), cx)
                })
            })
            .set(lines, cx);
        self.problems
            .get_or_insert_with(|| {
                input.update(cx, |input, cx| {
                    input.create_overview_ruler_decorations_collection(Vec::new(), cx)
                })
            })
            .set(marks, cx);
        self.diagnostics = Some(current);
    }
}

/// The bytes of `text` to underline for `diagnostic`. Of a long one, such as about a
/// whole file, only the first line is underlined, so that the text stays readable. A
/// place without an extent, such as where a sign is missing, takes the character at
/// it, or the one before it at the end of a line. Lines past the end of the text
/// stand for its last line.
fn underlined(text: &Rope, diagnostic: &Diagnostic) -> Range<usize> {
    let last = text.lines_len().saturating_sub(1) as u32;
    let offset = |point| {
        let mut position = editor_position(point);
        position.line = position.line.min(last);
        text.position_to_offset(&position)
    };
    let (start, mut end) = (offset(diagnostic.start), offset(diagnostic.end));
    let first = text.offset_to_point(start).row;
    if text.offset_to_point(end).row >= first + UNDERLINED_LINES {
        end = text.line_end_offset(first);
    }
    if start < end {
        return start..end;
    }
    let on_line = |character: &char| !matches!(character, '\r' | '\n');
    match text.chars_at(start).next().filter(on_line) {
        Some(at) => start..start + at.len_utf8(),
        None => {
            let before = text.chars_at(start).prev().filter(on_line);
            start - before.map_or(0, char::len_utf8)..start
        }
    }
}

/// Tells the editor component the pairs and the grammars of all languages.
pub(super) fn configure_languages(platform: &Platform, cx: &mut App) {
    let languages = platform.services().get::<SourceLanguages>();
    for language in languages.iter().flat_map(|languages| languages.all()) {
        let pairs = language.closing_pairs.iter().map(|pair| {
            let closing = AutoClosingPair::new(pair.open, pair.close);
            if pair.code_only {
                closing.not_in([SyntaxContext::String, SyntaxContext::Comment])
            } else {
                closing
            }
        });
        set_language_config(
            language.name,
            LanguageConfig::default().auto_closing_pairs(pairs),
            cx,
        );
        let grammars = LanguageRegistry::singleton();
        if let Some(grammar) = language.grammar.and_then(|name| grammars.language(name)) {
            grammars.register(language.name, &grammar);
        }
    }
}

/// Finds a one-based character position without scanning the line prefix.
pub(super) fn text_point_at(text: &Rope, offset: usize) -> TextPoint {
    let point = text.offset_to_point(offset);
    let column = text.slice_line(point.row).byte_to_char_idx(point.column);
    TextPoint::new(point.row + 1, column + 1)
}

/// Moves the caret of `input` to `position`, and gives the editor the
/// keyboard when `take_keyboard`. The component's own way to move the caret
/// always gives it the keyboard.
pub(super) fn place_caret(
    input: &mut EditorState,
    position: Position,
    take_keyboard: bool,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) {
    if take_keyboard {
        input.set_cursor_position(position, window, cx);
    } else {
        let offset = input.text().position_to_offset(&position);
        input.set_selected_range(offset..offset, cx);
    }
}

/// The editor's zero-based position of a one-based point.
pub(super) fn editor_position(point: TextPoint) -> Position {
    Position::new(
        point.line.saturating_sub(1) as u32,
        point.column.saturating_sub(1) as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use retrowork_platform::{
        ActivationContext, ActivationError, CommandContext, CommandError, DocumentFactory,
        DocumentKind, Module, ModuleManifest, OpenRequest, OpenedDocument, Shell, SourceLanguage,
        ViewProvider,
    };
    use std::cell::RefCell;

    /// A read-only Rust document that the user opens at a place. The text keeps its
    /// identity between frames, and a test can deliver it later.
    #[derive(Clone)]
    struct RustSource(Rc<RefCell<Arc<str>>>, Option<Reveal>);
    impl ViewProvider for RustSource {
        fn content(&self, _: &Shell) -> ViewContent {
            ViewContent::Source(SourceModel {
                text: self.0.borrow().clone(),
                editing: None,
                reveal: self.1,
                message: String::new(),
                actions: Vec::new(),
                language: Some("rust"),
                style: Default::default(),
            })
        }
    }
    impl DocumentFactory for RustSource {
        fn open(
            &self,
            _: &OpenRequest<'_>,
            _: &mut CommandContext<'_>,
        ) -> Result<OpenedDocument, CommandError> {
            Ok(OpenedDocument {
                title: "main.rs".into(),
                provider: Rc::new(self.clone()),
            })
        }
    }
    impl Module for RustSource {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.rust", "Rust", semver::Version::new(0, 1, 0))
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.document_factory(DocumentKind::literal("test.rust"), Rc::new(self.clone()))
        }
    }

    /// Text above the size the editor parses synchronously, so each change
    /// leaves a background parse pending.
    fn large_source() -> Arc<str> {
        Arc::from("fn item() -> &'static str { \"é\" }\n".repeat(10_000))
    }

    #[test]
    fn a_long_problem_is_underlined_in_its_first_line() {
        let text = Rope::from_str("fn one() {\n    two();\n    three();\n}\n");
        let problem = |last: usize| Diagnostic {
            start: TextPoint::new(1, 4),
            end: TextPoint::new(last, 2),
            severity: Severity::Note,
            message: String::new(),
            source: String::new(),
            details: Default::default(),
        };
        let shown = [3, 4].map(|last| text.slice(underlined(&text, &problem(last))).to_string());
        assert_eq!(shown, ["one() {\n    two();\n ", "one() {"]);
    }

    /// Only a bracket right before or after the cursor counts, also next to
    /// multi-byte characters and at either end of the text.
    #[test]
    fn a_bracket_is_looked_for_only_next_to_the_cursor() {
        let text = Rope::from_str("é(x)é");
        let found: Vec<_> = [0, 2, 3, 4, 5, 7]
            .into_iter()
            .map(|cursor| next_to_bracket(&text, cursor))
            .collect();
        assert_eq!(found, [false, true, true, true, true, false]);
        assert!(!next_to_bracket(&Rope::from_str(""), 0));
    }

    /// The editor's highlighter keeps colouring the rest of a file around a
    /// syntax error, and its style runs never split a multi-byte character.
    #[test]
    fn rust_highlighting_survives_incomplete_code_and_unicode() {
        use gpui::{
            base::input::HighlightStyleResolver as _,
            component::{
                Rope,
                highlighter::{HighlightTheme, SyntaxHighlighter},
            },
        };
        let text = "fn main() {\n    let s = \"héllo 日本\";\n    // ünïcode 🚀\n    if s.is_empty( {\n        return\n";
        let mut highlighter = SyntaxHighlighter::new("rust");
        assert!(highlighter.update(None, &Rope::from_str(text), None));
        let theme = HighlightTheme::default_light();
        let styles = highlighter.styles(&(0..text.len()), &*theme);
        assert_eq!(styles.first().unwrap().0.start, 0);
        assert_eq!(styles.last().unwrap().0.end, text.len());
        for (range, _) in &styles {
            assert!(
                text.is_char_boundary(range.start) && text.is_char_boundary(range.end),
                "{range:?} splits a character"
            );
        }
        let colour = |part: &str| {
            let start = text.find(part).unwrap();
            styles
                .iter()
                .find(|(range, _)| range.contains(&start))
                .and_then(|(_, style)| style.color)
        };
        let expected = |capture: &str| theme.style(capture).and_then(|style| style.color);
        assert_eq!(colour("fn"), expected("keyword"));
        assert_eq!(colour("héllo"), expected("string"));
        assert_eq!(colour("ünïcode"), expected("comment"));
        assert_eq!(colour("if"), expected("keyword"));
        assert_eq!(colour("return"), expected("keyword"));
        assert!(expected("keyword").is_some() && expected("keyword") != expected("string"));
    }

    /// A source document whose editing session the test holds, with the place
    /// that it was last asked to show.
    #[derive(Clone)]
    struct EditableSource(
        DocumentSession,
        Arc<str>,
        Rc<std::cell::Cell<Option<Reveal>>>,
    );
    impl ViewProvider for EditableSource {
        fn content(&self, _: &Shell) -> ViewContent {
            ViewContent::Source(SourceModel {
                text: self.1.clone(),
                editing: Some(self.0.clone()),
                reveal: self.2.get(),
                message: String::new(),
                actions: Vec::new(),
                language: None,
                style: Default::default(),
            })
        }
        fn session(&self) -> Option<DocumentSession> {
            Some(self.0.clone())
        }
        fn handle(
            &self,
            event: retrowork_platform::ViewEvent,
            _: &mut CommandContext<'_>,
        ) -> Result<(), CommandError> {
            use retrowork_platform::{ViewEvent, document_session::SourceEvent};
            match &event {
                ViewEvent::Native(event) => {
                    if let Some(SourceEvent::Edited(text)) = event.get() {
                        self.0.edit(text.clone());
                    }
                }
                ViewEvent::Reveal(point) => self.2.set(Some(Reveal {
                    point: *point,
                    serial: 1,
                })),
                _ => {}
            }
            Ok(())
        }
    }
    /// Source documents whose editing sessions the test holds, by resource.
    #[derive(Clone)]
    struct EditableSources(Rc<Vec<(String, EditableSource)>>);
    impl DocumentFactory for EditableSources {
        fn open(
            &self,
            request: &OpenRequest<'_>,
            _: &mut CommandContext<'_>,
        ) -> Result<OpenedDocument, CommandError> {
            let (_, source) = (self.0.iter())
                .find(|(name, _)| name == request.resource)
                .expect("the test made the document");
            Ok(OpenedDocument {
                title: request.resource.into(),
                provider: Rc::new(source.clone()),
            })
        }
    }
    impl Module for EditableSources {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.editable", "Editable", semver::Version::new(0, 1, 0))
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.document_factory(
                DocumentKind::literal("test.editable"),
                Rc::new(self.clone()),
            )
        }
    }

    fn open_editable_source(
        cx: &mut TestAppContext,
        name: &str,
        source: &str,
    ) -> (AnyWindowHandle, Entity<Workbench>, DocumentSession) {
        let (window, workbench, mut sessions) =
            open_editable_sources(cx, name, &[("edit.txt", source)]);
        (window, workbench, sessions.remove(0))
    }

    /// Makes a document of each resource and text in `sources` and opens the
    /// first one in a new window.
    fn open_editable_sources(
        cx: &mut TestAppContext,
        name: &str,
        sources: &[(&str, &str)],
    ) -> (AnyWindowHandle, Entity<Workbench>, Vec<DocumentSession>) {
        let documents: Vec<_> = (sources.iter())
            .map(|&(resource, source)| {
                let path = std::env::temp_dir().join(format!(
                    "retrowork-{name}-{}-{resource}",
                    std::process::id()
                ));
                std::fs::write(&path, source).unwrap();
                let session = DocumentSession::new(
                    retrowork_platform::document_file::DocumentFile::open(
                        retrowork_platform::here().files(),
                        &path,
                        source.len() as u64,
                    )
                    .unwrap(),
                );
                std::fs::remove_file(&path).unwrap();
                let editable = EditableSource(session, Arc::from(source), Rc::default());
                (resource.to_owned(), editable)
            })
            .collect();
        let sessions = (documents.iter())
            .map(|(_, editable)| editable.0.clone())
            .collect();
        let platform = Platform::builder()
            .module(EditableSources(Rc::new(documents)))
            .build();
        let (window, workbench) = open_test_workbench(platform, cx);
        open_resource(cx, window, &workbench, sources[0].0);
        (window, workbench, sessions)
    }

    /// Opens the test document `resource` in the group with the focus.
    fn open_resource(
        cx: &mut TestAppContext,
        window: AnyWindowHandle,
        workbench: &Entity<Workbench>,
        resource: &str,
    ) {
        cx.update_window(window, |_, window, cx| {
            workbench.update(cx, |workbench, cx| {
                workbench
                    .platform
                    .shell_mut()
                    .open_document(DocumentKind::literal("test.editable"), resource);
                workbench.platform.flush_requests().unwrap();
                workbench.after_change(window, cx);
            })
        })
        .unwrap();
        draw(cx, window);
    }

    /// Runs `command` as its menu item does.
    fn run_command(
        cx: &mut TestAppContext,
        window: AnyWindowHandle,
        workbench: &Entity<Workbench>,
        command: &'static str,
    ) {
        cx.update_window(window, |_, window, cx| {
            workbench.update(cx, |workbench, cx| {
                workbench.execute(&CommandId::literal(command), None, window, cx)
            })
        })
        .unwrap();
        draw(cx, window);
    }

    /// The text of the editor with the history, of the mirror, and of the
    /// session, and where the two editors' carets are.
    fn views(
        cx: &mut TestAppContext,
        workbench: &Entity<Workbench>,
        session: &DocumentSession,
    ) -> ([String; 3], [usize; 2]) {
        workbench.read_with(cx, |workbench, cx| {
            let live = workbench
                .source_editors
                .values()
                .next()
                .unwrap()
                .input
                .read(cx);
            let mirror = workbench.mirrors.values().next().unwrap().input.read(cx);
            (
                [
                    live.text().to_string(),
                    mirror.text().to_string(),
                    session.text().to_string(),
                ],
                [live.cursor(), mirror.cursor()],
            )
        })
    }

    /// Typing in the second view of a document and undoing from the first
    /// works as in one view: the word goes back in one step, and the session
    /// has each edit once.
    #[gpui::test]
    fn a_word_typed_in_one_view_is_undone_in_one_step_from_the_other(cx: &mut TestAppContext) {
        use retrowork_platform::core::{COMMAND_FOCUS_OTHER_GROUP, COMMAND_SPLIT_RIGHT};

        let (window, workbench, session) = open_editable_source(cx, "split-undo", "start");
        run_command(cx, window, &workbench, COMMAND_SPLIT_RIGHT);
        let revision = session.revision();
        cx.simulate_input(window, "word");
        draw(cx, window);
        let typed = "wordstart".to_owned();
        assert_eq!(
            views(cx, &workbench, &session),
            ([typed.clone(), typed.clone(), typed], [4, 0])
        );
        assert_eq!(
            session.revision(),
            revision + 4,
            "each keystroke reaches the session once"
        );

        run_command(cx, window, &workbench, COMMAND_FOCUS_OTHER_GROUP);
        assert_eq!(
            views(cx, &workbench, &session).1,
            [0, 4],
            "the editors trade carets with their groups"
        );
        cx.simulate_keystrokes(window, "ctrl-z");
        draw(cx, window);
        let start = "start".to_owned();
        assert_eq!(
            views(cx, &workbench, &session).0,
            [start.clone(), start.clone(), start]
        );
    }

    /// Closing the view whose editor holds the history leaves that history
    /// in the other view, where undo and redo go on from it.
    #[gpui::test]
    fn the_history_outlives_the_view_that_held_it(cx: &mut TestAppContext) {
        use retrowork_platform::core::{
            COMMAND_CLOSE_DOCUMENT, COMMAND_FOCUS_OTHER_GROUP, COMMAND_SPLIT_RIGHT,
        };

        let (window, workbench, session) = open_editable_source(cx, "split-close", "start");
        run_command(cx, window, &workbench, COMMAND_SPLIT_RIGHT);
        cx.simulate_input(window, "one ");
        draw(cx, window);
        run_command(cx, window, &workbench, COMMAND_FOCUS_OTHER_GROUP);
        cx.simulate_input(window, "two ");
        cx.simulate_keystrokes(window, "ctrl-z");
        draw(cx, window);
        assert_eq!(views(cx, &workbench, &session).0[2], "one start");

        run_command(cx, window, &workbench, COMMAND_CLOSE_DOCUMENT);
        let (remaining, caret) = workbench.read_with(cx, |workbench, cx| {
            let groups = workbench.platform.shell().editor_groups();
            let live = workbench.source_editors.values().next().unwrap();
            assert!(workbench.mirrors.is_empty() && groups.split().is_none());
            assert_eq!(live.place.group, groups.focused().id());
            (
                live.input.read(cx).text().to_string(),
                live.input.read(cx).cursor(),
            )
        });
        assert_eq!(
            (remaining.as_str(), caret),
            ("one start", 4),
            "the caret of the view that stays"
        );

        cx.simulate_keystrokes(window, "ctrl-z");
        draw(cx, window);
        assert_eq!(session.text().to_string(), "start");
        cx.simulate_keystrokes(window, "ctrl-y");
        cx.simulate_keystrokes(window, "ctrl-y");
        draw(cx, window);
        assert_eq!(session.text().to_string(), "two one start");
    }

    /// The editor that shows the test document `resource` in the group at
    /// `index`, if one does.
    fn editor_in(
        workbench: &Workbench,
        resource: &str,
        index: usize,
    ) -> Option<Entity<EditorState>> {
        let shell = workbench.platform.shell();
        let document = (shell.documents().iter()).find(|document| document.resource == resource)?;
        let group = shell.editor_groups().groups().get(index)?.id();
        [&workbench.source_editors, &workbench.mirrors]
            .into_iter()
            .filter_map(|editors| editors.get(&document.id))
            .find(|editor| editor.place.group == group)
            .map(|editor| editor.input.clone())
    }

    /// Text a tool puts in a document in the group without the focus, as
    /// formatting on Save All does, is shown there and leaves the keyboard in
    /// the group with the focus.
    #[gpui::test]
    fn a_tool_change_in_the_other_group_leaves_the_keyboard_in_place(cx: &mut TestAppContext) {
        use retrowork_platform::core::{
            COMMAND_CLOSE_DOCUMENT, COMMAND_FOCUS_OTHER_GROUP, COMMAND_SPLIT_RIGHT,
        };

        let sources = [("a.txt", "alpha"), ("b.txt", "beta")];
        let (window, workbench, sessions) = open_editable_sources(cx, "background", &sources);
        open_resource(cx, window, &workbench, "b.txt");
        run_command(cx, window, &workbench, COMMAND_SPLIT_RIGHT);
        // The first group keeps only a.txt; the second one has b.txt.
        run_command(cx, window, &workbench, COMMAND_FOCUS_OTHER_GROUP);
        run_command(cx, window, &workbench, COMMAND_CLOSE_DOCUMENT);
        run_command(cx, window, &workbench, COMMAND_FOCUS_OTHER_GROUP);

        let (alpha, beta) = (&sessions[0], &sessions[1]);
        (alpha.replace(alpha.revision(), "ALPHA".into(), Some(TextPoint::new(1, 3)))).unwrap();
        draw(cx, window);
        cx.update_window(window, |_, window, cx| {
            let workbench = workbench.read(cx);
            let shown = editor_in(workbench, "a.txt", 0).unwrap();
            let shown = shown.read(cx);
            assert_eq!(
                (shown.text().to_string(), shown.cursor()),
                ("ALPHA".into(), 2)
            );
            let focused = editor_in(workbench, "b.txt", 1).unwrap();
            assert!(focused.read(cx).focus_handle(cx).is_focused(window));
        })
        .unwrap();
        cx.simulate_input(window, "x");
        draw(cx, window);
        assert_eq!(
            [alpha.text().to_string(), beta.text().to_string()],
            ["ALPHA", "xbeta"]
        );
    }

    /// A command that opens a document and goes to its editor asks for the
    /// keyboard before there is an editor.
    #[gpui::test]
    fn an_editor_takes_the_keyboard_that_was_asked_for_before_it_was_there(
        cx: &mut TestAppContext,
    ) {
        let sources = [("a.txt", "alpha"), ("b.txt", "beta")];
        let (window, workbench, sessions) = open_editable_sources(cx, "enter", &sources);
        workbench.update(cx, |workbench, _| {
            (workbench.platform.shell_mut()).request_focus(FocusTarget::DocumentEditor);
        });
        open_resource(cx, window, &workbench, "b.txt");
        cx.simulate_input(window, "x");
        draw(cx, window);
        assert_eq!(sessions[1].text().to_string(), "xbeta");
    }

    /// A jump moves the caret while a frame is drawn. The toolkit can keep such
    /// a change to itself, so the frame starts the wait for the caret to rest.
    #[gpui::test]
    fn a_frame_that_moves_the_caret_waits_for_it_to_rest(cx: &mut TestAppContext) {
        let (window, workbench, session) = open_editable_source(cx, "rest", "one\ntwo\n");
        draw(cx, window);
        let there = TextPoint::new(2, 2);
        workbench.update(cx, |workbench, _| {
            workbench.caret_rest = None;
            let id = workbench.platform.shell().active_document().unwrap().id;
            let document = ViewTarget::Document(id);
            let jump = retrowork_platform::ViewEvent::Reveal(there);
            workbench.platform.view_event(&document, jump).unwrap();
        });
        let waits = cx.update_window(window, |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            workbench.read(cx).caret_rest.is_some()
        });
        assert!(waits.unwrap());
        assert_eq!(session.cursor(), there);
    }

    /// While a tab covers one view of a document, the other view shows text a
    /// tool puts in it, and so does the covered view once it is in front.
    #[gpui::test]
    fn a_view_shows_a_tool_change_while_the_other_view_is_covered(cx: &mut TestAppContext) {
        use retrowork_platform::core::COMMAND_SPLIT_RIGHT;

        let sources = [("a.txt", "alpha"), ("b.txt", "beta")];
        let (window, workbench, sessions) = open_editable_sources(cx, "covered", &sources);
        run_command(cx, window, &workbench, COMMAND_SPLIT_RIGHT);
        open_resource(cx, window, &workbench, "b.txt");

        let alpha = &sessions[0];
        (alpha.replace(alpha.revision(), "ALPHA".into(), None)).unwrap();
        let replaced = alpha.revision();
        draw(cx, window);
        let text = |cx: &mut TestAppContext, index| {
            workbench.read_with(cx, |workbench, cx| {
                editor_in(workbench, "a.txt", index)
                    .map(|editor| editor.read(cx).text().to_string())
            })
        };
        assert_eq!(text(cx, 0).as_deref(), Some("ALPHA"));
        assert_eq!(alpha.revision(), replaced, "the echo is not an edit");

        open_resource(cx, window, &workbench, "a.txt");
        assert_eq!(text(cx, 1).as_deref(), Some("ALPHA"));
        assert_eq!(text(cx, 0).as_deref(), Some("ALPHA"));
    }

    #[gpui::test]
    fn colors_move_with_the_text_until_newer_ones_are_known(cx: &mut TestAppContext) {
        use gpui::EntityInputHandler as _;

        let (window, workbench, session) = open_editable_source(cx, "semantic", "a Thing");
        let publish = |revision, range| {
            let kind = SemanticKind::Type;
            let colors = SemanticHighlighting::Colors([SemanticColor { range, kind }].into());
            session.set_semantic_highlighting(revision, Some(colors));
        };
        let ranges = |cx: &mut TestAppContext| {
            draw(cx, window);
            workbench.read_with(cx, |workbench, cx| {
                let editor = workbench.source_editors.values().next().unwrap();
                let layers = editor.semantic.layers.iter();
                layers
                    .flat_map(|(_, layer)| layer.get_ranges(cx))
                    .collect::<Vec<_>>()
            })
        };
        let analyzed = session.revision();
        publish(analyzed, 2..7);
        draw(cx, window);
        assert_eq!(ranges(cx), std::slice::from_ref(&(2..7)));

        cx.update_window(window, |_, window, cx| {
            let editor = workbench.read(cx).source_editors.values().next().unwrap();
            editor.input.clone().update(cx, |input, cx| {
                input.replace_text_in_range(Some(0..0), "in ", window, cx);
            });
        })
        .unwrap();
        assert_ne!(session.revision(), analyzed);
        assert_eq!(ranges(cx), std::slice::from_ref(&(5..10)));
        publish(analyzed, 0..1);
        assert_eq!(ranges(cx), std::slice::from_ref(&(5..10)), "a late answer");

        publish(session.revision(), 0..2);
        assert_eq!(ranges(cx), std::slice::from_ref(&(0..2)));
        session.set_semantic_highlighting(session.revision(), None);
        assert!(ranges(cx).is_empty());
    }

    /// Text that a tool puts in the session reaches the editor with the
    /// cursor where the tool asked for it, or else where it was, and the
    /// editor's report of it is not counted as an edit.
    #[gpui::test]
    fn replaced_text_moves_the_cursor_only_when_asked(cx: &mut TestAppContext) {
        let (window, workbench, session) = open_editable_source(cx, "replace", "start");
        let cursor = |cx: &mut TestAppContext| {
            workbench.read_with(cx, |workbench, cx| {
                let (_, editor) = workbench.source_editors.iter().next().unwrap();
                let state = editor.input.read(cx);
                (state.text().to_string(), state.cursor_position())
            })
        };
        assert_eq!(cursor(cx), ("start".into(), Position::new(0, 0)));

        let revision = session.revision();
        session
            .replace(revision, "hello world".into(), Some(TextPoint::new(1, 6)))
            .unwrap();
        let replaced = session.revision();
        draw(cx, window);
        assert_eq!(cursor(cx), ("hello world".into(), Position::new(0, 5)));
        assert_eq!(session.revision(), replaced, "the echo is not an edit");

        session
            .replace(replaced, "hello there world".into(), None)
            .unwrap();
        draw(cx, window);
        assert_eq!(
            cursor(cx),
            ("hello there world".into(), Position::new(0, 5))
        );

        // The tool can also select what the user may want to change.
        session
            .replace_selecting(session.revision(), "hello new world".into(), 6..9)
            .unwrap();
        draw(cx, window);
        let selected = workbench.read_with(cx, |workbench, cx| {
            let editor = workbench.source_editors.values().next().unwrap();
            editor.input.read(cx).selected_range()
        });
        assert_eq!(selected, 6..9);
    }

    /// Tab goes through what a tool left to fill in, also when an argument is
    /// itself filled in with a call.
    #[gpui::test]
    fn tab_goes_from_one_blank_to_the_next(cx: &mut TestAppContext) {
        let (window, workbench, session) = open_editable_source(cx, "blanks", "\n");
        workbench.update(cx, |workbench, _| {
            (workbench.platform.shell_mut()).request_focus(FocusTarget::DocumentEditor);
        });
        let mut fill = |text: &str, blanks: [Range<usize>; 3], keys: &str| {
            let blanks = blanks.into_iter().map(|blank| vec![blank]).collect();
            (session.replace_with_blanks(session.revision(), text.into(), blanks)).unwrap();
            draw(cx, window);
            draw(cx, window);
            cx.simulate_keystrokes(window, keys);
            draw(cx, window);
            session.text().to_string()
        };
        let call = "put(key, value)\n";
        let blanks = [4..7, 9..14, 15..15];
        let typed = fill(call, blanks.clone(), "a tab b shift-tab c tab tab ;");
        assert_eq!(typed, "put(c, b);\n");

        fill(call, blanks.clone(), "");
        let inner = [8..9, 11..12, 13..13];
        let typed = fill("put(two(a, b), value)\n", inner, "1 tab 2 tab tab 3 tab ;");
        assert_eq!(typed, "put(two(1, 2), 3);\n");

        // Escape or a caret elsewhere ends it: Tab indents again.
        for leave in ["escape x", "x right"] {
            let typed = fill(call, blanks.clone(), &format!("{leave} tab y"));
            assert!(typed.contains("value") && typed.contains(" y"), "{typed}");
        }
    }

    /// Enter and Paste add the line breaks that the text has, at every caret and in one
    /// step for Undo.
    #[gpui::test]
    fn new_lines_end_like_the_others(cx: &mut TestAppContext) {
        let (window, workbench, session) = open_editable_source(cx, "breaks", "one\r\n  two\r\n");
        let editor = workbench.read_with(cx, |workbench, _| {
            let editor = workbench.source_editors.values().next().unwrap();
            editor.input.clone()
        });
        cx.update_window(window, |_, window, cx| {
            editor.update(cx, |editor, cx| editor.focus(window, cx));
        })
        .unwrap();
        let text = || session.text().to_string();
        cx.simulate_keystrokes(window, "down end enter z");
        assert_eq!(text(), "one\r\n  two\r\n  z\r\n");
        cx.simulate_keystrokes(window, "ctrl-z ctrl-z");
        assert_eq!(text(), "one\r\n  two\r\n");

        cx.write_to_clipboard(gpui::ClipboardItem::new_string("a\nb\n".into()));
        editor.update(cx, |editor, cx| {
            editor.set_selections(vec![(0..0, false), (5..5, false)], cx);
        });
        cx.simulate_keystrokes(window, "ctrl-v z");
        assert_eq!(text(), "a\r\nb\r\nzone\r\na\r\nb\r\nz  two\r\n");
        cx.simulate_keystrokes(window, "ctrl-z ctrl-z");
        assert_eq!(text(), "one\r\n  two\r\n");
    }

    /// A question has the keyboard, also when a tool changes the text behind it, and
    /// gives it back as soon as it is answered.
    #[gpui::test]
    fn a_question_has_the_keyboard(cx: &mut TestAppContext) {
        let (window, workbench, session) = open_editable_source(cx, "question", "old\n");
        draw(cx, window);
        let request = retrowork_platform::NameRequest {
            kind: "test",
            title: "Name".into(),
            detail: String::new(),
            confirm: "OK",
            name: "name".into(),
            selected: retrowork_platform::NamePart::All,
            problem: None,
            is_secret: false,
            cancel: None,
            command: CommandId::literal("output.clear"),
            args: Default::default(),
        };
        cx.update_window(window, |_, window, cx| {
            workbench.update(cx, |workbench, cx| {
                let shell = workbench.platform.shell_mut();
                shell.request_focus(FocusTarget::DocumentEditor);
                shell.ask_name(request);
                workbench.after_change(window, cx);
            });
        })
        .unwrap();
        for (text, typed) in [("old\n", "x"), ("new\n", "y")] {
            (session.replace_selecting(session.revision(), text.into(), 0..0)).unwrap();
            draw(cx, window);
            draw(cx, window);
            cx.simulate_keystrokes(window, typed);
            draw(cx, window);
            assert_eq!(session.text(), text);
        }
        cx.simulate_keystrokes(window, "enter z");
        draw(cx, window);
        assert_eq!(session.text(), "znew\n");
    }

    /// A question can change while it is asked. It keeps what the user has typed.
    #[gpui::test]
    fn an_open_question_changes(cx: &mut TestAppContext) {
        let (window, workbench, _) = open_editable_source(cx, "change", "old\n");
        let question = |name: &str, problem: Option<&str>| retrowork_platform::NameRequest {
            kind: "test",
            title: "Name".into(),
            detail: String::new(),
            confirm: "OK",
            name: name.into(),
            selected: retrowork_platform::NamePart::All,
            problem: problem.map(str::to_owned),
            is_secret: false,
            cancel: None,
            command: CommandId::literal("output.clear"),
            args: Default::default(),
        };
        let change = |request, is_new, cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, cx| {
                workbench.update(cx, |workbench, cx| {
                    let shell = workbench.platform.shell_mut();
                    if is_new {
                        shell.ask_name(request);
                    } else {
                        shell.change_name_request(request);
                    }
                    workbench.after_change(window, cx);
                    let dialog = workbench.name_dialog.as_ref()?;
                    let problem = dialog.request.borrow().problem.clone();
                    Some((dialog.input.read(cx).value().to_string(), problem))
                })
            })
            .unwrap()
        };
        let shown =
            |name: &str, problem: Option<&str>| Some((name.to_owned(), problem.map(str::to_owned)));
        assert_eq!(change(question("name", None), false, cx), None);
        change(question("name", None), true, cx);
        assert_eq!(
            change(question("r#name", None), false, cx),
            shown("r#name", None)
        );
        draw(cx, window);
        cx.simulate_keystrokes(window, "x");
        let refused = question("name", Some("No."));
        assert_eq!(change(refused, false, cx), shown("x", Some("No.")));
    }

    /// The text does not move when the bar above it opens, grows and closes, unless the
    /// line with the caret would leave the screen.
    #[gpui::test]
    fn a_bar_leaves_the_text_where_it_is(cx: &mut TestAppContext) {
        use super::super::find::BarMode;

        let text: String = (1..=200).map(|line| format!("line {line}\n")).collect();
        let (window, workbench, _) = open_editable_source(cx, "bar", &text);
        draw(cx, window);
        let editor = workbench.read_with(cx, |workbench, _| {
            let editor = workbench.source_editors.values().next().unwrap();
            editor.input.clone()
        });
        let show = |caret: usize, first: usize, cx: &mut TestAppContext| {
            editor.update(cx, |editor, cx| {
                let caret = editor.text().line_start_offset(caret);
                editor.set_selected_range(caret..caret, cx);
                let height = f64::from(editor.line_height().unwrap());
                editor.set_scroll_y_f64(-(first as f64) * height, cx);
            });
            draw(cx, window);
        };
        let top = |cx: &mut TestAppContext| {
            draw(cx, window);
            editor.read_with(cx, |editor, _| editor.row_bounds(60).unwrap().top())
        };
        let turn = |mode: Option<BarMode>, cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, cx| {
                workbench.update(cx, |workbench, cx| match mode {
                    Some(mode) => workbench.open_bar(mode, window, cx),
                    None => {
                        let id = *workbench.source_editors.keys().next().unwrap();
                        workbench.close_bar(&Searched::Document(id), window, cx);
                    }
                });
            })
            .unwrap();
        };
        show(60, 50, cx);
        let before = top(cx);
        for mode in [Some(BarMode::Find), Some(BarMode::Replace), None] {
            turn(mode, cx);
            assert_eq!(top(cx), before, "{mode:?}");
        }
        show(50, 50, cx);
        let height = editor.read_with(cx, |editor, _| editor.line_height().unwrap());
        turn(Some(BarMode::Find), cx);
        let caret = top(cx) - height * 10.;
        let area = editor.read_with(cx, |editor, _| editor.text_bounds().unwrap());
        assert_eq!(caret, area.top());
    }

    /// The text of a tool changes only the lines that differ: the caret stays
    /// where it is on the screen, the other lines keep their colours, and an
    /// undo leaves nothing selected that the next letter would replace.
    #[gpui::test]
    fn a_tool_changes_lines_without_moving_the_screen(cx: &mut TestAppContext) {
        use gpui::component::input::Undo;

        let lines = |count| "a Thing\n".repeat(count);
        let (window, workbench, session) = open_editable_source(cx, "screen", &lines(400));
        let color = |line: usize| SemanticColor {
            range: line * 8 + 2..line * 8 + 7,
            kind: SemanticKind::Type,
        };
        let colors = SemanticHighlighting::Colors((0..400).map(color).collect());
        session.set_semantic_highlighting(session.revision(), Some(colors));
        let state = |cx: &mut TestAppContext| {
            draw(cx, window);
            draw(cx, window);
            workbench.read_with(cx, |workbench, cx| {
                let editor = workbench.source_editors.values().next().unwrap();
                let state = editor.input.read(cx);
                let caret = state.cursor()..state.cursor();
                let place = state.range_to_bounds(&caret).unwrap().origin;
                let (_, colors) = &editor.semantic.layers[0];
                (state.selected_range(), place, colors.get_ranges(cx))
            })
        };
        let caret = 300 * 8 + 1;
        draw(cx, window);
        cx.update_window(window, |_, window, cx| {
            let input = editor_in(workbench.read(cx), "edit.txt", 0).unwrap();
            input.update(cx, |input, cx| {
                input.set_cursor_position(Position::new(300, 1), window, cx);
            });
        })
        .unwrap();
        let (_, place, _) = state(cx);

        let text = format!("one\ntwo\n{}other\n{}", lines(350), lines(49));
        let revision = session.revision();
        session.replace(revision, text.into(), None).unwrap();
        let (selection, after, colors) = state(cx);
        assert_eq!((selection, after), (caret + 8..caret + 8, place));
        let expected = (0..350).map(|line| color(line + 1).range);
        let below = (351..400).map(|line| {
            let Range { start, end } = color(line + 1).range;
            start - 2..end - 2
        });
        assert_eq!(colors, expected.chain(below).collect::<Vec<_>>());

        cx.dispatch_action(window, Undo);
        assert_eq!(session.text().to_string(), lines(400));
        let (selection, ..) = state(cx);
        assert_eq!(selection, caret..caret);
    }

    #[gpui::test]
    fn reversed_multiline_selection_reports_ordered_bytes(cx: &mut TestAppContext) {
        let prefix = "header\nshort\n";
        let repetitions = 16_384;
        let source = format!("{prefix}{}\nfooter", "é🦀".repeat(repetitions));
        let range = "header\n".len()..source.len() - "\nfooter".len();
        let (window, workbench, session) = open_editable_source(cx, "selection", &source);
        cx.update(|cx| {
            workbench.update(cx, |workbench, cx| {
                let editor = workbench.source_editors.values().next().unwrap();
                editor.input.update(cx, |state, cx| {
                    state.set_selected_range_with_direction(range.clone(), true, cx);
                });
            });
        });
        draw(cx, window);

        let start = TextPoint::new(2, 1);
        assert_eq!(session.cursor(), start);
        assert_eq!(session.selection(), Some(range.clone()));
        workbench.read_with(cx, |workbench, cx| {
            let state = workbench
                .source_editors
                .values()
                .next()
                .unwrap()
                .input
                .read(cx);
            assert_eq!(
                text_point_at(state.text(), range.end),
                TextPoint::new(3, repetitions * 2 + 1),
            );
        });
    }

    /// A read-only source whose language the test changes, as Save As does
    /// when it gives a file another extension.
    #[derive(Clone)]
    struct Switchable(Arc<str>, Rc<std::cell::Cell<Option<&'static str>>>);
    impl ViewProvider for Switchable {
        fn content(&self, _: &Shell) -> ViewContent {
            ViewContent::Source(SourceModel {
                text: self.0.clone(),
                editing: None,
                reveal: None,
                message: String::new(),
                actions: Vec::new(),
                language: self.1.get(),
                style: Default::default(),
            })
        }
    }
    impl DocumentFactory for Switchable {
        fn open(
            &self,
            _: &OpenRequest<'_>,
            _: &mut CommandContext<'_>,
        ) -> Result<OpenedDocument, CommandError> {
            Ok(OpenedDocument {
                title: "any".into(),
                provider: Rc::new(self.clone()),
            })
        }
    }
    impl Module for Switchable {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled(
                "test.switchable",
                "Switchable",
                semver::Version::new(0, 1, 0),
            )
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            let languages = Rc::new(SourceLanguages::new(cx.module().clone()));
            languages.register(
                cx,
                SourceLanguage {
                    name: "rust",
                    extensions: &["rs"],
                    match_brackets: true,
                    ..SourceLanguage::default()
                },
            )?;
            cx.provide(languages)?;
            cx.document_factory(
                DocumentKind::literal("test.switchable"),
                Rc::new(self.clone()),
            )
        }
    }

    /// A change of language with the cursor and the text unchanged marks the
    /// brackets in Rust and clears them in anything else.
    #[gpui::test]
    fn brackets_follow_a_change_of_language_under_a_still_cursor(cx: &mut TestAppContext) {
        let language = Rc::new(std::cell::Cell::new(None));
        let platform = Platform::builder()
            .module(Switchable(Arc::from("(a)"), language.clone()))
            .build();
        let (window, workbench) = open_test_workbench(platform, cx);
        let run = |cx: &mut TestAppContext, change: &dyn Fn(&mut Workbench)| {
            cx.update_window(window, |_, window, cx| {
                workbench.update(cx, |workbench, cx| {
                    change(workbench);
                    workbench.after_change(window, cx);
                })
            })
            .unwrap();
            draw(cx, window);
        };
        let pair = |cx: &mut TestAppContext| {
            workbench.read_with(cx, |workbench, _| {
                let (_, editor) = workbench.source_editors.iter().next().unwrap();
                editor.brackets.pair
            })
        };
        run(cx, &|workbench| {
            workbench
                .platform
                .shell_mut()
                .open_document(DocumentKind::literal("test.switchable"), "any");
            workbench.platform.flush_requests().unwrap();
        });
        assert_eq!(pair(cx), None, "plain text has no brackets to match");
        language.set(Some("rust"));
        run(cx, &|_| {});
        assert_eq!(pair(cx), Some((0, 2)));
        language.set(None);
        run(cx, &|_| {});
        assert_eq!(pair(cx), None);
    }

    #[gpui::test]
    fn a_text_that_arrives_late_leaves_the_keyboard_in_place(cx: &mut TestAppContext) {
        let text: Rc<RefCell<Arc<str>>> = Rc::default();
        let place = Reveal {
            point: TextPoint::new(2, 4),
            serial: 1,
        };
        let platform = Platform::builder()
            .module(RustSource(text.clone(), Some(place)))
            .build();
        let (window, workbench) = open_test_workbench(platform, cx);
        let caret = |cx: &mut TestAppContext| {
            draw(cx, window);
            cx.update_window(window, |_, window, cx| {
                let editor = (workbench.read(cx).source_editors.values().next().unwrap())
                    .input
                    .read(cx);
                let has_keyboard = editor.focus_handle(cx).is_focused(window);
                (editor.cursor_position(), has_keyboard)
            })
            .unwrap()
        };
        let change = |cx: &mut TestAppContext,
                      change: &dyn Fn(&mut Workbench, &mut Window, &mut App)| {
            cx.update_window(window, |_, window, cx| {
                workbench.update(cx, |workbench, cx| {
                    change(workbench, window, cx);
                    workbench.after_change(window, cx);
                })
            })
            .unwrap();
        };
        change(cx, &|workbench, _, _| {
            (workbench.platform.shell_mut())
                .open_document(DocumentKind::literal("test.rust"), "main.rs");
            workbench.platform.flush_requests().unwrap();
        });
        assert_eq!(caret(cx), (Position::new(0, 0), true));

        change(cx, &|workbench, window, cx| {
            workbench.focus.focus(window, cx);
        });
        *text.borrow_mut() = "mod a;\nmod b;\n".into();
        assert_eq!(caret(cx), (Position::new(1, 3), false));

        // The place is the same in what the user had not saved, which comes later still.
        *text.borrow_mut() = "mod new;\nmod a;\nmod b;\n".into();
        assert_eq!(caret(cx), (Position::new(1, 3), false));
        draw(cx, window);
        workbench.read_with(cx, |workbench, cx| {
            let editor = workbench.source_editors.values().next().unwrap();
            assert_eq!(editor.input.read(cx).scroll_y_f64(), 0.);
        });
    }

    #[gpui::test]
    fn closing_a_document_releases_its_editor_and_pending_parse(cx: &mut TestAppContext) {
        let platform = Platform::builder()
            .module(RustSource(Rc::new(RefCell::new(large_source())), None))
            .build();
        let (window, workbench) = open_test_workbench(platform, cx);
        let run = |cx: &mut TestAppContext, change: &dyn Fn(&mut Workbench)| {
            cx.update_window(window, |_, window, cx| {
                workbench.update(cx, |workbench, cx| {
                    change(workbench);
                    workbench.after_change(window, cx);
                })
            })
            .unwrap();
            draw(cx, window);
        };
        run(cx, &|workbench| {
            workbench
                .platform
                .shell_mut()
                .open_document(DocumentKind::literal("test.rust"), "main.rs");
            workbench.platform.flush_requests().unwrap();
        });
        let (id, editor) = workbench.read_with(cx, |workbench, cx| {
            let (id, editor) = workbench.source_editors.iter().next().unwrap();
            assert_eq!(editor.input.read(cx).language_name(), "rust");
            (*id, editor.input.downgrade())
        });

        run(cx, &|workbench| workbench.platform.close_document(id));
        assert!(
            editor.upgrade().is_none(),
            "a closed document keeps its editor, parser and tree alive"
        );
        // The cancelled parse must not wake up and apply its result later.
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        draw(cx, window);
        assert!(workbench.read_with(cx, |workbench, _| workbench.source_editors.is_empty()));
    }
}
