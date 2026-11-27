//! The bar above a source editor for Find, Replace and Go to Line.
//!
//! A search that is neither whole-word nor a regular expression is the editor
//! component's own: its search session finds and highlights the matches,
//! counts them, steps through them and replaces them. Whole-word and
//! regular-expression searches use a [`Pattern`] to find the matches; the
//! bar selects each one in the editor and changes the text through the
//! editor's edit methods. Either way a replacement is an ordinary edit: the
//! editor reports it to the document, which becomes modified, and one
//! Replace All is one undo step.

use super::{sources::editor_position, *};
use gpui::component::{
    Disableable as _, Selectable as _,
    button::{Button, ButtonVariants as _},
    input::{EditorState, Escape, RopeExt as _},
};
use retrowork_platform::{
    DocumentId,
    text_search::{
        MAX_MATCHES, MAX_REPLACED_BYTES, Pattern, SearchOptions, fits_after_replacing, locate,
    },
};

/// Tells the user why `action`, "Replace" or "Replace All", did nothing.
fn too_large(action: &str, limit: usize) -> String {
    format!(
        "{action} would make the document larger than {} MiB",
        limit / (1024 * 1024)
    )
}

/// What a bar button does when clicked.
type Click = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// What the bar is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BarMode {
    Find,
    Replace,
    GoToLine,
}

/// The state of one editor's bar. It is created with the editor and kept
/// while the document stays open, so a closed bar remembers its query.
pub(super) struct SearchBar {
    /// What is showing; `None` while the bar is closed.
    mode: Option<BarMode>,
    query: Entity<InputState>,
    replacement: Entity<InputState>,
    line: Entity<InputState>,
    options: SearchOptions,
    /// The compiled query of a whole-word or regular-expression search.
    pattern: Option<Pattern>,
    /// Its matches in the editor's text, and the one the bar is at.
    matches: Vec<Range<usize>>,
    current: usize,
    /// What the last action did, in one line.
    message: String,
    /// Why the query cannot be searched, in one line; empty when it can.
    problem: String,
    /// The text typed in the line field that Go to Line refused.
    rejected: String,
    /// Whether the document accepts edits.
    editable: bool,
    _subscriptions: Vec<Subscription>,
}

impl SearchBar {
    pub(super) fn new(id: DocumentId, window: &mut Window, cx: &mut Context<Workbench>) -> Self {
        let field = |window: &mut Window, cx: &mut Context<Workbench>, placeholder: &str| {
            let placeholder = placeholder.to_owned();
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let query = field(window, cx, "Find");
        let replacement = field(window, cx, "Replace with");
        let line = field(window, cx, "Line or line:column");
        let subscriptions = vec![
            cx.subscribe_in(
                &query,
                window,
                move |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => this.refresh_search(id, true, cx),
                    InputEvent::PressEnter { shift, .. } => {
                        this.step_search(id, !shift, window, cx)
                    }
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &replacement,
                window,
                move |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.replace_match(id, window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &line,
                window,
                move |this, line, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        // The text that was refused keeps its explanation.
                        let typed = line.read(cx).value().to_string();
                        this.edit_bar(id, cx, |bar| {
                            if bar.rejected != typed {
                                bar.message.clear();
                            }
                        })
                    }
                    InputEvent::PressEnter { .. } => this.go_to_line(id, window, cx),
                    _ => {}
                },
            ),
        ];
        Self {
            mode: None,
            query,
            replacement,
            line,
            options: SearchOptions::default(),
            pattern: None,
            matches: Vec::new(),
            current: 0,
            message: String::new(),
            problem: String::new(),
            rejected: String::new(),
            editable: false,
            _subscriptions: subscriptions,
        }
    }

    pub(super) fn set_editable(&mut self, editable: bool) {
        self.editable = editable;
        if !editable && self.mode == Some(BarMode::Replace) {
            self.mode = Some(BarMode::Find);
        }
    }

    /// Whether the bar searches with a pattern of its own instead of the
    /// editor component's search session.
    fn uses_pattern(&self) -> bool {
        !self.options.is_plain()
    }

    /// Finds the matches again for the current query, options and text.
    pub(super) fn refresh(&mut self, editor: &Entity<EditorState>, cx: &mut App) {
        self.problem.clear();
        self.matches.clear();
        self.pattern = None;
        self.current = 0;
        let query = self.query.read(cx).value().to_string();
        if !self.uses_pattern() {
            let ignore_case = !self.options.case_sensitive;
            editor.update(cx, |editor, cx| {
                editor.set_search_query(query, ignore_case, cx)
            });
            return;
        }
        editor.update(cx, |editor, cx| editor.set_search_query("", true, cx));
        match Pattern::new(&query, self.options) {
            Ok(pattern) => {
                let state = editor.read(cx);
                let text = state.text().to_string();
                let from = state.selected_range().start;
                self.matches = pattern.matches(&text);
                self.current = self
                    .matches
                    .iter()
                    .position(|found| found.start >= from)
                    .unwrap_or(0);
                self.pattern = Some(pattern);
            }
            Err(problem) => self.problem = problem,
        }
    }

    /// The current match and the number of matches, such as `2/5`.
    fn count(&self, editor: &EditorState) -> String {
        let (current, total) = if self.uses_pattern() {
            (self.current, self.matches.len())
        } else {
            let matcher = &editor.search_session().matcher;
            (matcher.current_match_index(), matcher.len())
        };
        let more = if total >= MAX_MATCHES { "+" } else { "" };
        if total == 0 {
            "0/0".into()
        } else {
            format!("{}/{total}{more}", current + 1)
        }
    }

    /// Selects the match the bar is at, which also scrolls it into view.
    fn show_current(&self, editor: &Entity<EditorState>, cx: &mut App) {
        let found = if self.uses_pattern() {
            self.matches.get(self.current).cloned()
        } else {
            let matcher = &editor.read(cx).search_session().matcher;
            matcher
                .matched_ranges()
                .get(matcher.current_match_index())
                .cloned()
        };
        if let Some(found) = found {
            editor.update(cx, |editor, cx| editor.set_selected_range(found, cx));
        }
    }

    /// Moves to the next or the previous match, wrapping around.
    fn step(&mut self, forward: bool, editor: &Entity<EditorState>, cx: &mut App) {
        if self.uses_pattern() {
            let total = self.matches.len();
            if total > 0 {
                self.current = (self.current + if forward { 1 } else { total - 1 }) % total;
            }
            self.show_current(editor, cx);
            return;
        }
        let found = editor.update(cx, |editor, cx| {
            if forward {
                editor.next_search_match(cx)
            } else {
                editor.previous_search_match(cx)
            }
        });
        if let Some(found) = found {
            editor.update(cx, |editor, cx| editor.set_selected_range(found, cx));
        }
    }

    /// Replaces the current match and moves on to the next, unless the
    /// document would grow past `limit` bytes; then it changes nothing and
    /// says so.
    fn replace_one(
        &mut self,
        limit: usize,
        editor: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let template = self.replacement.read(cx).value().to_string();
        let replaced = if let (true, Some(pattern)) = (self.uses_pattern(), &self.pattern) {
            let Some(found) = self.matches.get(self.current).cloned() else {
                return;
            };
            let text = editor.read(cx).text().to_string();
            let Some(replacement) = pattern.replacement(&text, &found, &template, limit) else {
                self.message = too_large("Replace", limit);
                return;
            };
            editor.update(cx, |editor, cx| {
                editor.set_selected_range(found.clone(), cx);
                editor.replace(replacement.clone(), window, cx);
            });
            // Look for the next match after the text just put in.
            let after = found.start + replacement.len();
            editor.update(cx, |editor, cx| editor.set_selected_range(after..after, cx));
            true
        } else {
            let state = editor.read(cx);
            let matcher = &state.search_session().matcher;
            let current = matcher
                .matched_ranges()
                .get(matcher.current_match_index())
                .map(|found| found.len());
            let text_len = state.text().len();
            if current
                .is_some_and(|len| !fits_after_replacing(text_len, len, 1, template.len(), limit))
            {
                self.message = too_large("Replace", limit);
                return;
            }
            editor.update(cx, |editor, cx| {
                editor.replace_current_search_match(&template, window, cx)
            })
        };
        if replaced {
            if self.uses_pattern() {
                self.refresh(editor, cx);
            }
            self.message = "Replaced 1 match".into();
            self.show_current(editor, cx);
        }
    }

    /// Replaces every match in one edit, unless the document would grow past
    /// `limit` bytes; then it changes nothing and says so.
    fn replace_every(
        &mut self,
        limit: usize,
        editor: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let template = self.replacement.read(cx).value().to_string();
        let count = if let (true, Some(pattern)) = (self.uses_pattern(), &self.pattern) {
            let text = editor.read(cx).text().to_string();
            let Some((changed, count)) = pattern.replace_all(&text, &template, limit) else {
                self.message = too_large("Replace All", limit);
                return;
            };
            if count > 0 {
                editor.update(cx, |editor, cx| editor.replace_all(changed, window, cx));
            }
            count
        } else {
            let state = editor.read(cx);
            let found = state.search_session().matcher.matched_ranges();
            let matched = found.iter().map(|range| range.len()).sum();
            if !fits_after_replacing(
                state.text().len(),
                matched,
                found.len(),
                template.len(),
                limit,
            ) {
                self.message = too_large("Replace All", limit);
                return;
            }
            editor.update(cx, |editor, cx| {
                editor.replace_all_search_matches(&template, window, cx)
            })
        };
        if self.uses_pattern() {
            self.refresh(editor, cx);
        }
        self.message = match count {
            0 => "No matches to replace".into(),
            1 => "Replaced 1 match".into(),
            count => format!("Replaced {count} matches"),
        };
    }

    fn focus_field(&self, window: &mut Window, cx: &mut App) {
        let field = match self.mode {
            Some(BarMode::GoToLine) => &self.line,
            _ => &self.query,
        };
        field.update(cx, |field, cx| {
            field.focus(window, cx);
            field.select_all(window, cx);
        });
    }
}

impl Workbench {
    /// Shows the bar of the active source in `mode` and focuses its field.
    pub(super) fn open_bar(&mut self, mode: BarMode, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = (self.platform.shell().active_document()).map(|document| document.id) else {
            return;
        };
        let Some(editor) = self.source_editors.get_mut(&id) else {
            return;
        };
        let (input, bar) = (editor.input.clone(), &mut editor.bar);
        if mode == BarMode::Replace && !bar.editable {
            return;
        }
        bar.mode = Some(mode);
        bar.message.clear();
        bar.problem.clear();
        if mode == BarMode::GoToLine {
            input.update(cx, |input, cx| input.close_search(cx));
            bar.line
                .update(cx, |line, cx| line.set_value("", window, cx));
        } else {
            bar.refresh(&input, cx);
        }
        bar.focus_field(window, cx);
        cx.notify();
    }

    /// Hides the bar and gives the editor the keyboard.
    pub(super) fn close_bar(
        &mut self,
        id: DocumentId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.source_editors.get_mut(&id) else {
            return;
        };
        editor.bar.mode = None;
        editor.input.update(cx, |input, cx| {
            input.close_search(cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Runs `change` on the bar of document `id` and redraws.
    fn edit_bar(
        &mut self,
        id: DocumentId,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut SearchBar),
    ) {
        if let Some(editor) = self.source_editors.get_mut(&id) {
            change(&mut editor.bar);
            cx.notify();
        }
    }

    /// Finds the matches again after the query, an option or the text changed.
    pub(super) fn refresh_search(&mut self, id: DocumentId, reveal: bool, cx: &mut Context<Self>) {
        let Some(editor) = self.source_editors.get_mut(&id) else {
            return;
        };
        if !matches!(editor.bar.mode, Some(BarMode::Find | BarMode::Replace)) {
            return;
        }
        let input = editor.input.clone();
        editor.bar.refresh(&input, cx);
        if reveal {
            editor.bar.message.clear();
            editor.bar.show_current(&input, cx);
        }
        cx.notify();
    }

    fn toggle_option(
        &mut self,
        id: DocumentId,
        change: impl FnOnce(&mut SearchOptions),
        cx: &mut Context<Self>,
    ) {
        self.edit_bar(id, cx, |bar| change(&mut bar.options));
        self.refresh_search(id, true, cx);
    }

    pub(super) fn step_search(
        &mut self,
        id: DocumentId,
        forward: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.source_editors.get_mut(&id) else {
            return;
        };
        let input = editor.input.clone();
        editor.bar.message.clear();
        editor.bar.step(forward, &input, cx);
        cx.notify();
    }

    fn replace_match(&mut self, id: DocumentId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.source_editors.get_mut(&id) else {
            return;
        };
        if editor.bar.editable {
            let input = editor.input.clone();
            editor
                .bar
                .replace_one(MAX_REPLACED_BYTES, &input, window, cx);
            cx.notify();
        }
    }

    fn replace_all_matches(&mut self, id: DocumentId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.source_editors.get_mut(&id) else {
            return;
        };
        if editor.bar.editable {
            let input = editor.input.clone();
            editor
                .bar
                .replace_every(MAX_REPLACED_BYTES, &input, window, cx);
            cx.notify();
        }
    }

    /// Moves the cursor to the place typed in the bar, or says why it cannot.
    fn go_to_line(&mut self, id: DocumentId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.source_editors.get_mut(&id) else {
            return;
        };
        let typed = editor.bar.line.read(cx).value().to_string();
        let located = {
            let text = editor.input.read(cx).text();
            let lines = text.lines_len();
            locate(&typed, lines, |index| {
                let line = text.slice_line(index).to_string();
                // The editor counts a lone `\r` as a character; only the one
                // that ends a CRLF line, which another line follows, is part
                // of the line break.
                let text = match line.strip_suffix('\r') {
                    Some(text) if index + 1 < lines => text,
                    _ => &line,
                };
                text.chars().count()
            })
        };
        match located {
            Ok(point) => {
                editor.bar.mode = None;
                editor.bar.message.clear();
                let input = editor.input.clone();
                // Sent before the cursor moves, so a history sees where it was.
                self.view_event(
                    &ViewTarget::Document(id),
                    ViewEvent::Jump(Some(point)),
                    window,
                    cx,
                );
                input.update(cx, |input, cx| {
                    input.close_search(cx);
                    input.set_cursor_position(editor_position(point), window, cx)
                });
                self.platform.shell_mut().set_status(format!(
                    "Moved to line {}, column {}",
                    point.line, point.column
                ));
            }
            Err(message) => {
                editor.bar.message = message;
                editor.bar.rejected = typed;
            }
        }
        cx.notify();
    }
}

/// What the bar shows now, already read from the editor and its fields.
pub(super) struct BarView {
    pub(super) id: DocumentId,
    mode: BarMode,
    options: SearchOptions,
    editable: bool,
    count: String,
    message: String,
    query: Entity<InputState>,
    replacement: Entity<InputState>,
    line: Entity<InputState>,
}

impl SearchBar {
    pub(super) fn view(&self, id: DocumentId, editor: &EditorState) -> Option<BarView> {
        Some(BarView {
            id,
            mode: self.mode?,
            options: self.options,
            editable: self.editable,
            count: self.count(editor),
            message: if self.problem.is_empty() || self.mode == Some(BarMode::GoToLine) {
                self.message.clone()
            } else {
                self.problem.clone()
            },
            query: self.query.clone(),
            replacement: self.replacement.clone(),
            line: self.line.clone(),
        })
    }
}

impl Workbench {
    /// Draws the bar: fields, option toggles, buttons and what they found.
    pub(super) fn render_bar(
        frame: &SharedFrame,
        view: BarView,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let BarView {
            id,
            mode,
            options,
            editable,
            count,
            message,
            query,
            replacement,
            line,
        } = view;
        let field = |input: &Entity<InputState>, name: &str, label: &str| {
            let state = input.read(cx);
            div()
                .relative()
                .flex_1()
                .child(Input::new(input).small())
                .child(
                    Probe::new(name, Role::TextField, label)
                        .value(state.value().to_string())
                        .focused(state.focus_handle(cx).is_focused(window))
                        .element(frame),
                )
        };
        let button = |name: &str, label: &str, selected: bool, disabled: bool, on_click: Click| {
            div()
                .relative()
                .child(
                    Button::new(eid(name))
                        .label(label.to_owned())
                        .xsmall()
                        .ghost()
                        .selected(selected)
                        .disabled(disabled)
                        .on_click(on_click),
                )
                .child(
                    Probe::new(name, Role::Button, label)
                        .selected(selected)
                        .disabled_reason(disabled.then(|| "Nothing to do".to_owned()))
                        .element(frame),
                )
        };
        let text = |name: &str, label: &str, value: &str| {
            div().relative().child(value.to_owned()).child(
                Probe::new(name, Role::Text, label)
                    .value(value)
                    .element(frame),
            )
        };
        let found = count != "0/0";
        let row = div().flex().flex_row().items_center().gap_2();
        let first = match mode {
            BarMode::GoToLine => row
                .child(field(&line, "doc.goto.line", "Line"))
                .child(button(
                    "doc.goto.go",
                    "Go",
                    false,
                    false,
                    Box::new(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.go_to_line(id, window, cx);
                    })),
                ))
                .child(text("doc.goto.message", "Go to Line message", &message))
                .child(Self::close_button(frame, "doc.goto.close", id, cx)),
            BarMode::Find | BarMode::Replace => row
                .child(field(&query, "doc.find.query", "Find"))
                .child(button(
                    "doc.find.case",
                    "Aa",
                    options.case_sensitive,
                    false,
                    Box::new(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_option(id, |o| o.case_sensitive = !o.case_sensitive, cx)
                    })),
                ))
                .child(button(
                    "doc.find.word",
                    "W",
                    options.whole_word,
                    false,
                    Box::new(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_option(id, |o| o.whole_word = !o.whole_word, cx)
                    })),
                ))
                .child(button(
                    "doc.find.regex",
                    ".*",
                    options.regex,
                    false,
                    Box::new(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_option(id, |o| o.regex = !o.regex, cx)
                    })),
                ))
                .child(button(
                    "doc.find.previous",
                    "↑",
                    false,
                    !found,
                    Box::new(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.step_search(id, false, window, cx)
                    })),
                ))
                .child(button(
                    "doc.find.next",
                    "↓",
                    false,
                    !found,
                    Box::new(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.step_search(id, true, window, cx)
                    })),
                ))
                .child(text("doc.find.count", "Matches", &count))
                .child(text("doc.find.message", "Find message", &message))
                .child(Self::close_button(frame, "doc.find.close", id, cx)),
        };
        let replace_row = (mode == BarMode::Replace && editable).then(|| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(field(&replacement, "doc.find.replacement", "Replace with"))
                .child(button(
                    "doc.find.replace",
                    "Replace",
                    false,
                    !found,
                    Box::new(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.replace_match(id, window, cx)
                    })),
                ))
                .child(button(
                    "doc.find.replace-all",
                    "Replace All",
                    false,
                    !found,
                    Box::new(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.replace_all_matches(id, window, cx)
                    })),
                ))
        });
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_1()
            .bg(chrome())
            .border_b_1()
            .border_color(border_light())
            .child(first)
            .children(replace_row)
            .into_any_element()
    }

    fn close_button(
        frame: &SharedFrame,
        name: &str,
        id: DocumentId,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        div()
            .relative()
            .child(Button::new(eid(name)).label("✕").xsmall().ghost().on_click(
                cx.listener(move |this, _: &ClickEvent, window, cx| this.close_bar(id, window, cx)),
            ))
            .child(Probe::new(name, Role::Button, "Close").element(frame))
    }

    /// Closes the bar on Escape, or lets another handler take the key.
    pub(super) fn on_escape(
        id: DocumentId,
    ) -> impl Fn(&mut Workbench, &Escape, &mut Window, &mut Context<Workbench>) + 'static {
        move |this, _, window, cx| {
            if this
                .source_editors
                .get(&id)
                .is_some_and(|e| e.bar.mode.is_some())
            {
                this.close_bar(id, window, cx);
            } else {
                cx.propagate();
            }
        }
    }
}
