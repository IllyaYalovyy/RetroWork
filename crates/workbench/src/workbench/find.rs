//! The bar above an editor for Find, Replace and Go to Line. The text of a
//! view, such as the output of a program, only has Find.
//!
//! A search that is neither whole-word nor a regular expression is the editor
//! component's own: its search session finds and highlights the matches,
//! counts them, steps through them and replaces them. Whole-word and
//! regular-expression searches use a [`Pattern`] to find the matches; the
//! bar selects each one in the editor and changes the text through the
//! editor's edit methods. Either way a replacement is an ordinary edit: the
//! editor reports it to the document, which becomes modified, and one
//! Replace All is one undo step.

use super::{
    render::probed_tooltip,
    sources::{caret_in_view, editor_position, exchange_all, scroll_to_caret},
    *,
};
use gpui::{
    assets::IconName,
    component::{
        Disableable as _, Selectable as _,
        button::{Button, ButtonVariants as _},
        input::{EditorState, Escape, RopeExt as _},
    },
};
use retrowork_platform::{
    DocumentId, counted,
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

/// The editor that a bar belongs to.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Searched {
    /// The one of this document that holds its history.
    Document(DocumentId),
    /// The one with the text of a view that is drawn with this prefix.
    Text(Rc<str>),
}

/// The state of one editor's bar. It is created with the editor and kept as
/// long as that, so a closed bar remembers its query.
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
    pub(super) fn new(
        searched: Searched,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) -> Self {
        let field = |window: &mut Window, cx: &mut Context<Workbench>, placeholder: &str| {
            let placeholder = placeholder.to_owned();
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let query = field(window, cx, "Find");
        let replacement = field(window, cx, "Replace with");
        let line = field(window, cx, "Line or line:column");
        let [of_query, of_replacement, of_line] = [(); 3].map(|()| searched.clone());
        let subscriptions = vec![
            cx.subscribe_in(
                &query,
                window,
                move |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => this.refresh_search(&of_query, true, cx),
                    InputEvent::PressEnter { shift, .. } => this.step_search(&of_query, !shift, cx),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &replacement,
                window,
                move |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.replace_match(&of_replacement, window, cx);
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
                        this.edit_bar(&of_line, cx, |bar| {
                            if bar.rejected != typed {
                                bar.message.clear();
                            }
                        })
                    }
                    InputEvent::PressEnter { .. } => this.go_to_line(&of_line, window, cx),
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

    /// Whether one of its fields has the keyboard.
    pub(super) fn has_keyboard(&self, window: &Window, cx: &App) -> bool {
        ([&self.query, &self.replacement, &self.line].iter())
            .any(|field| field.read(cx).focus_handle(cx).is_focused(window))
    }

    /// Finds the matches again in a text that changed, if the bar is open.
    pub(super) fn text_changed(&mut self, editor: &Entity<EditorState>, cx: &mut App) {
        if matches!(self.mode, Some(BarMode::Find | BarMode::Replace)) {
            self.refresh(editor, cx);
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
        let state = editor.read(cx);
        let mut text = state.text().clone();
        let count = if let (true, Some(pattern)) = (self.uses_pattern(), &self.pattern) {
            let replaced = pattern.replace_all(&text.to_string(), &template, limit);
            let Some((changed, count)) = replaced else {
                self.message = too_large("Replace All", limit);
                return;
            };
            text = changed.into();
            count
        } else {
            let found = state.search_session().matcher.matched_ranges();
            let matched = found.iter().map(|range| range.len()).sum();
            if !fits_after_replacing(text.len(), matched, found.len(), template.len(), limit) {
                self.message = too_large("Replace All", limit);
                return;
            }
            for range in found.iter().rev() {
                text.replace(range.clone(), &template);
            }
            found.len()
        };
        if count > 0 {
            editor.update(cx, |editor, cx| exchange_all(editor, &text, window, cx));
        }
        if self.uses_pattern() {
            self.refresh(editor, cx);
        }
        self.message = match count {
            0 => "No matches to replace".into(),
            count => format!("Replaced {}", counted(count, "match")),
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
    /// The editor that is `searched` and its bar.
    fn search_bar(&mut self, searched: &Searched) -> Option<(Entity<EditorState>, &mut SearchBar)> {
        match searched {
            Searched::Document(id) => {
                let editor = self.source_editors.get_mut(id)?;
                Some((editor.input.clone(), editor.bar.as_mut()?))
            }
            Searched::Text(prefix) => {
                let text = self.texts.get_mut(&**prefix)?;
                Some((text.input.clone(), &mut text.bar))
            }
        }
    }

    /// Shows a bar in `mode` and gives it the keyboard. A search is in the
    /// text of a view if that has the keyboard, and else in the active source.
    pub(super) fn open_bar(&mut self, mode: BarMode, window: &mut Window, cx: &mut Context<Self>) {
        let text = (self.focused_text.as_deref())
            .filter(|_| mode == BarMode::Find)
            .map(|prefix| Searched::Text(prefix.into()));
        let active = self.platform.shell().active_document();
        let Some(searched) = text.or(active.map(|active| Searched::Document(active.id))) else {
            return;
        };
        let Some((input, bar)) = self.search_bar(&searched) else {
            return;
        };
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
        searched: &Searched,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((input, bar)) = self.search_bar(searched) else {
            return;
        };
        bar.mode = None;
        input.update(cx, |input, cx| {
            input.close_search(cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Runs `change` on a bar and redraws.
    fn edit_bar(
        &mut self,
        searched: &Searched,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut SearchBar),
    ) {
        if let Some((_, bar)) = self.search_bar(searched) {
            change(bar);
            cx.notify();
        }
    }

    /// Finds the matches again after the query, an option or the text changed.
    pub(super) fn refresh_search(
        &mut self,
        searched: &Searched,
        reveal: bool,
        cx: &mut Context<Self>,
    ) {
        let Some((input, bar)) = self.search_bar(searched) else {
            return;
        };
        if !matches!(bar.mode, Some(BarMode::Find | BarMode::Replace)) {
            return;
        }
        bar.refresh(&input, cx);
        if reveal {
            bar.message.clear();
            bar.show_current(&input, cx);
            self.reveal_match(searched, cx);
        }
        cx.notify();
    }

    /// Scrolls a match that was not on the screen into view with some lines
    /// around it. A review scrolls to the caret by itself.
    fn reveal_match(&self, searched: &Searched, cx: &mut Context<Self>) {
        let input = match searched {
            Searched::Document(id) => (self.source_editors.get(id))
                .filter(|editor| editor.place.review.is_none())
                .map(|editor| &editor.input),
            Searched::Text(prefix) => self.texts.get(&**prefix).map(|text| &text.input),
        };
        if let Some(input) = input {
            input.update(cx, |state, cx| {
                if !caret_in_view(state, state.scroll_y_f64()) {
                    scroll_to_caret(state, 0, cx);
                }
            });
        }
    }

    fn toggle_option(
        &mut self,
        searched: &Searched,
        change: impl FnOnce(&mut SearchOptions),
        cx: &mut Context<Self>,
    ) {
        self.edit_bar(searched, cx, |bar| change(&mut bar.options));
        self.refresh_search(searched, true, cx);
    }

    fn step_search(&mut self, searched: &Searched, forward: bool, cx: &mut Context<Self>) {
        if let Some((input, bar)) = self.search_bar(searched) {
            bar.message.clear();
            bar.step(forward, &input, cx);
            self.reveal_match(searched, cx);
            cx.notify();
        }
    }

    fn replace_match(&mut self, searched: &Searched, window: &mut Window, cx: &mut Context<Self>) {
        let Some((input, bar)) = self.search_bar(searched) else {
            return;
        };
        if bar.editable {
            bar.replace_one(MAX_REPLACED_BYTES, &input, window, cx);
            self.reveal_match(searched, cx);
            cx.notify();
        }
    }

    fn replace_all_matches(
        &mut self,
        searched: &Searched,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((input, bar)) = self.search_bar(searched) else {
            return;
        };
        if bar.editable {
            bar.replace_every(MAX_REPLACED_BYTES, &input, window, cx);
            cx.notify();
        }
    }

    /// Moves the cursor to the place typed in the bar, or says why it cannot.
    fn go_to_line(&mut self, searched: &Searched, window: &mut Window, cx: &mut Context<Self>) {
        let &Searched::Document(id) = searched else {
            return;
        };
        let Some((input, bar)) = self.search_bar(searched) else {
            return;
        };
        let typed = bar.line.read(cx).value().to_string();
        let located = {
            let text = input.read(cx).text();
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
                bar.mode = None;
                bar.message.clear();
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
                bar.message = message;
                bar.rejected = typed;
            }
        }
        cx.notify();
    }
}

/// What the bar shows now, already read from the editor and its fields.
pub(super) struct BarView {
    searched: Searched,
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
    pub(super) fn view(&self, searched: Searched, editor: &EditorState) -> Option<BarView> {
        Some(BarView {
            searched,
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
        prefix: &str,
        view: BarView,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let BarView {
            searched,
            mode,
            options,
            editable,
            count,
            message,
            query,
            replacement,
            line,
        } = view;
        let name = |part: &str| format!("{prefix}.{part}");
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
        let probed = |part: &str, label: &str, selected: bool, disabled: bool, on_click: Click| {
            let id = name(part);
            let button = (Button::new(eid(&id)).xsmall().ghost())
                .selected(selected)
                .disabled(disabled)
                .on_click(on_click);
            let probe = Probe::new(&id, Role::Button, label)
                .selected(selected)
                .disabled_reason(disabled.then(|| "Nothing to do".to_owned()));
            (button, probe.element(frame))
        };
        let button = |part: &str, label: &str, disabled: bool, on_click: Click| {
            let (button, probe) = probed(part, label, false, disabled, on_click);
            div()
                .relative()
                .flex_none()
                .child(button.label(label.to_owned()))
                .child(probe)
        };
        // A button that shows an icon, and its label only in a tooltip.
        let icon = |part: &str,
                    icon: IconName,
                    label: &str,
                    selected: bool,
                    disabled: bool,
                    on_click: Click| {
            let (button, probe) = probed(part, label, selected, disabled, on_click);
            let tooltip = format!("{}.tooltip", name(part));
            div()
                .id(eid(&tooltip))
                .relative()
                .flex_none()
                .child(button.icon(Icon::new(icon)))
                .child(probe)
                .tooltip(probed_tooltip(label.to_owned(), tooltip, frame))
        };
        // A button that does `run` to what is searched.
        let click = |run: fn(&mut Self, &Searched, &mut Window, &mut Context<Self>)| -> Click {
            let searched = searched.clone();
            Box::new(cx.listener(move |this, _: &ClickEvent, window, cx| {
                run(this, &searched, window, cx);
            }))
        };
        let text = |name: &str, label: &str, value: &str| {
            div().relative().child(value.to_owned()).child(
                Probe::new(name, Role::Text, label)
                    .value(value)
                    .element(frame),
            )
        };
        let close = |part: &str| {
            let run = click(Self::close_bar);
            icon(part, IconName::X, "Close (Escape)", false, false, run)
        };
        let found = count != "0/0";
        let row = div().flex().flex_row().items_center().gap_2();
        let first = match mode {
            BarMode::GoToLine => row
                .child(field(&line, &name("goto.line"), "Line"))
                .child(button("goto.go", "Go", false, click(Self::go_to_line)))
                .child(text(&name("goto.message"), "Go to Line message", &message))
                .child(close("goto.close")),
            BarMode::Find | BarMode::Replace => row
                .child(field(&query, &name("find.query"), "Find"))
                .child(icon(
                    "find.case",
                    IconName::CaseSensitive,
                    "Match Case",
                    options.case_sensitive,
                    false,
                    click(|this, searched, _, cx| {
                        this.toggle_option(searched, |o| o.case_sensitive = !o.case_sensitive, cx)
                    }),
                ))
                .child(icon(
                    "find.word",
                    IconName::WholeWord,
                    "Whole Words",
                    options.whole_word,
                    false,
                    click(|this, searched, _, cx| {
                        this.toggle_option(searched, |o| o.whole_word = !o.whole_word, cx)
                    }),
                ))
                .child(icon(
                    "find.regex",
                    IconName::Regex,
                    "Regular Expression",
                    options.regex,
                    false,
                    click(|this, searched, _, cx| {
                        this.toggle_option(searched, |o| o.regex = !o.regex, cx)
                    }),
                ))
                .child(icon(
                    "find.previous",
                    IconName::ArrowUp,
                    "Previous Match (Shift+Enter)",
                    false,
                    !found,
                    click(|this, searched, _, cx| this.step_search(searched, false, cx)),
                ))
                .child(icon(
                    "find.next",
                    IconName::ArrowDown,
                    "Next Match (Enter)",
                    false,
                    !found,
                    click(|this, searched, _, cx| this.step_search(searched, true, cx)),
                ))
                .child(text(&name("find.count"), "Matches", &count))
                .child(text(&name("find.message"), "Find message", &message))
                .child(close("find.close")),
        };
        let replace_row = (mode == BarMode::Replace && editable).then(|| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(field(
                    &replacement,
                    &name("find.replacement"),
                    "Replace with",
                ))
                .child(button(
                    "find.replace",
                    "Replace",
                    !found,
                    click(Self::replace_match),
                ))
                .child(button(
                    "find.replace-all",
                    "Replace All",
                    !found,
                    click(Self::replace_all_matches),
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

    /// Closes the bar on Escape. Without one, a docked view gives the keyboard
    /// back to the editor, and else another handler takes the key.
    pub(super) fn on_escape(
        searched: Searched,
    ) -> impl Fn(&mut Workbench, &Escape, &mut Window, &mut Context<Workbench>) + 'static {
        move |this, _, window, cx| {
            let is_open = (this.search_bar(&searched)).is_some_and(|(_, bar)| bar.mode.is_some());
            if is_open {
                this.close_bar(&searched, window, cx);
            } else if matches!(searched, Searched::Text(_)) && !this.dialog_open {
                (this.platform.shell_mut()).request_focus(FocusTarget::DocumentEditor);
                this.after_change(window, cx);
            } else {
                cx.propagate();
            }
        }
    }
}
