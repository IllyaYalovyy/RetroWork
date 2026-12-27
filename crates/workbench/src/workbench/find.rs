//! The bar above an editor for Find, Replace and Go to Line. The text of a
//! view, such as the output of a program, only has Find.
//!
//! A [`Pattern`] finds the matches. The bar marks all of them in the text and
//! along the scroll bar, and selects the one it is at. The search of the editor
//! component knows neither whole words nor regular expressions and starts at
//! the top of the page instead of at the caret. A replacement is an ordinary
//! edit: the editor reports it to the document, which becomes modified, and one
//! Replace All is one undo step.
//!
//! When several lines are selected, a source can be searched in them alone, and
//! Replace starts with that. The lines are tinted then, and edits move them.
//!
//! What was searched last is offered in every bar, and Find Next goes on with it
//! while the bar is closed. Up and Down bring back earlier searches.

use super::{
    render::probed_tooltip,
    sources::{caret_in_view, editor_position, exchange_all, keep_in_place, scroll_to_caret},
    *,
};
use gpui::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _,
        button::{Button, ButtonVariants as _},
        input::{
            EditorState, Escape, MoveDown, MoveUp, OverviewRulerDecoration,
            OverviewRulerDecorationCollection, OverviewRulerLane, RangeDecoration,
            RangeDecorationCollection, RangeDecorationStyle, RopeExt as _,
        },
    },
};
use retrowork_platform::{
    DocumentId, counted,
    text_search::{MAX_MATCHES, MAX_REPLACED_BYTES, Pattern, SearchOptions, locate},
    word_at,
};

/// How much colour the matches have, and the one that the bar is at.
const MATCH: f32 = 0.28;
const CURRENT: f32 = 0.55;
/// How much of the colour of a selection the lines have that are searched alone.
const AREA: f32 = 0.4;
/// The height of a row of the bar, and the room around it.
const ROW: f32 = 24.;
const ROOM: f32 = 4.;
/// The room for the number of matches, so that the buttons do not move with it.
const COUNT_WIDTH: f32 = 72.;
/// How many searches can be brought back.
const MAX_PAST: usize = 50;
/// The most matches that are marked in the text.
const MAX_MARKS: usize = 10_000;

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

/// What the user looked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Search {
    query: String,
    options: SearchOptions,
}

impl Search {
    /// Whether all of `text` is one match.
    fn finds(&self, text: &str) -> bool {
        let all = 0..text.len();
        Pattern::new(&self.query, self.options)
            .is_ok_and(|pattern| pattern.matches(text, all.clone()).first() == Some(&all))
    }
}

/// The matches in the text of an editor and along its scroll bar.
struct Marks {
    places: RangeDecorationCollection,
    along_bar: OverviewRulerDecorationCollection,
}

/// The state of one editor's bar. It is created with the editor and kept as
/// long as that.
pub(super) struct SearchBar {
    /// What is showing; `None` while the bar is closed.
    mode: Option<BarMode>,
    query: Entity<InputState>,
    replacement: Entity<InputState>,
    line: Entity<InputState>,
    options: SearchOptions,
    /// The compiled query, unless it is no valid expression.
    pattern: Option<Pattern>,
    /// Its matches in the editor's text, and the one the bar is at.
    matches: Vec<Range<usize>>,
    current: usize,
    /// How they are shown, once there were any.
    marks: Option<Marks>,
    /// The selected lines that can be searched alone, once there were any. The
    /// editor moves them with the text.
    area: Option<RangeDecorationCollection>,
    /// Whether only they are searched.
    in_area: bool,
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
            marks: None,
            area: None,
            in_area: false,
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

    /// Whether it shows what it finds.
    pub(super) fn is_searching(&self) -> bool {
        matches!(self.mode, Some(BarMode::Find | BarMode::Replace))
    }

    /// How high it is drawn.
    fn height(&self) -> Pixels {
        let rows = match self.mode {
            None => return px(0.),
            Some(BarMode::Replace) => 2.,
            Some(_) => 1.,
        };
        // The line below it is as thin on every scale.
        px(rows * ROW + (rows + 1.) * ROOM) + gpui::px(1.)
    }

    /// The lines that can be searched alone, if they are still there.
    fn area(&self, cx: &App) -> Option<Range<usize>> {
        self.area.as_ref()?.get_ranges(cx).pop()
    }

    fn set_area(
        &mut self,
        lines: Option<Range<usize>>,
        editor: &Entity<EditorState>,
        cx: &mut App,
    ) {
        if lines.is_none() && self.area.is_none() {
            return;
        }
        let area = self.area.get_or_insert_with(|| {
            editor.update(cx, |editor, cx| {
                editor.create_range_decorations_collection(Vec::new(), cx)
            })
        });
        area.set(lines.into_iter().map(RangeDecoration::new).collect(), cx);
    }

    /// What is selected in `editor`, if that goes over several lines and is no match.
    fn selected_lines(&self, editor: &EditorState) -> Option<Range<usize>> {
        let selected = editor.selected_range();
        let row = |offset| editor.text().offset_to_point(offset).row;
        let is_match = self.matches.get(self.current) == Some(&selected);
        (!is_match && row(selected.start) != row(selected.end)).then_some(selected)
    }

    /// Searches all of the text again and forgets the lines.
    fn leave_area(&mut self, editor: &Entity<EditorState>, cx: &mut App) {
        self.in_area = false;
        self.set_area(None, editor, cx);
    }

    /// Searches only what is selected if that goes over several lines, and else what
    /// was selected before. The next time it searches all of the text again.
    fn toggle_area(&mut self, editor: &Entity<EditorState>, cx: &mut App) {
        if self.in_area {
            self.in_area = false;
            return;
        }
        let lines = self.selected_lines(editor.read(cx));
        if lines.is_some() {
            self.set_area(lines, editor, cx);
        }
        self.in_area = self.area(cx).is_some();
    }

    /// Finds the matches again in a text that changed, if the bar is open.
    pub(super) fn text_changed(&mut self, editor: &Entity<EditorState>, cx: &mut App) {
        if self.is_searching() {
            self.refresh(editor, cx);
        }
    }

    /// Finds the matches again for the current query, options and text, and marks
    /// them if the bar is open. The bar is then at the first one from the
    /// selection on.
    pub(super) fn refresh(&mut self, editor: &Entity<EditorState>, cx: &mut App) {
        self.problem.clear();
        self.matches.clear();
        self.pattern = None;
        match Pattern::new(&self.query.read(cx).value(), self.options) {
            Ok(pattern) => {
                let text = editor.read(cx).text().to_string();
                self.matches = pattern.matches(&text, self.searched_part(&text, cx));
                self.pattern = Some(pattern);
            }
            Err(problem) => self.problem = problem,
        }
        self.turn_to(editor.read(cx).selected_range().start);
        self.mark(editor, cx);
    }

    /// The bytes of `text` in which it searches. There are none when the lines are
    /// gone that are searched alone.
    fn searched_part(&self, text: &str, cx: &App) -> Range<usize> {
        if self.in_area {
            self.area(cx).unwrap_or_default()
        } else {
            0..text.len()
        }
    }

    /// Puts the bar at the first match from byte `start` on, or else at the first
    /// one of the text.
    fn turn_to(&mut self, start: usize) {
        let next = self.matches.partition_point(|found| found.start < start);
        self.current = if next < self.matches.len() { next } else { 0 };
    }

    /// Tints the lines while they are searched alone.
    fn tint_area(&self, cx: &mut App) {
        let Some(area) = &self.area else { return };
        let is_shown = self.is_searching() && self.in_area;
        let color = (cx.theme().selection).opacity(if is_shown { AREA } else { 0. });
        let tinted = (area.get_ranges(cx).into_iter())
            .map(|lines| {
                RangeDecoration::new(lines)
                    .with_style(RangeDecorationStyle::Fill)
                    .with_color(color)
            })
            .collect();
        area.set(tinted, cx);
    }

    /// Marks the matches while the bar is open. Of very many, those around the
    /// current one are marked.
    pub(super) fn mark(&mut self, editor: &Entity<EditorState>, cx: &mut App) {
        self.tint_area(cx);
        let shown: &[_] = if self.is_searching() {
            let first = self.current.saturating_sub(MAX_MARKS / 2);
            let last = (first + MAX_MARKS).min(self.matches.len());
            &self.matches[first..last]
        } else {
            &[]
        };
        if shown.is_empty() && self.marks.is_none() {
            return;
        }
        let marks = self.marks.get_or_insert_with(|| {
            editor.update(cx, |editor, cx| Marks {
                places: editor.create_range_decorations_collection(Vec::new(), cx),
                along_bar: editor.create_overview_ruler_decorations_collection(Vec::new(), cx),
            })
        });
        let color = cx.theme().warning;
        let current = self.matches.get(self.current);
        let place = |found: &Range<usize>| {
            let share = if Some(found) == current {
                CURRENT
            } else {
                MATCH
            };
            RangeDecoration::new(found.clone())
                .with_style(RangeDecorationStyle::Fill)
                .with_color(color.opacity(share))
        };
        let along_bar = |found: &Range<usize>| {
            OverviewRulerDecoration::new(found.clone())
                .with_lane(OverviewRulerLane::Center)
                .with_color(color)
        };
        marks.places.set(shown.iter().map(place).collect(), cx);
        (marks.along_bar).set(shown.iter().map(along_bar).collect(), cx);
    }

    /// The current match and the number of matches, such as `2/5`. Nothing for a query
    /// that is empty or cannot be searched.
    fn count(&self, cx: &App) -> String {
        let total = self.matches.len();
        let more = if total >= MAX_MATCHES { "+" } else { "" };
        if total > 0 {
            format!("{}/{total}{more}", self.current + 1)
        } else if self.problem.is_empty() && self.search(cx).is_some() {
            "No matches".into()
        } else {
            String::new()
        }
    }

    /// Selects the match the bar is at.
    fn show_current(&mut self, editor: &Entity<EditorState>, cx: &mut App) {
        if let Some(found) = self.matches.get(self.current).cloned() {
            editor.update(cx, |editor, cx| editor.set_selected_range(found, cx));
        }
        self.mark(editor, cx);
    }

    /// Selects the next match behind the selection or the last one before it.
    /// Behind the last one comes the first.
    fn step(&mut self, forward: bool, editor: &Entity<EditorState>, cx: &mut App) {
        let selected = editor.read(cx).selected_range();
        if forward {
            self.turn_to(selected.end);
        } else {
            let before = (self.matches).partition_point(|found| found.end <= selected.start);
            self.current = before
                .checked_sub(1)
                .unwrap_or(self.matches.len().max(1) - 1);
        }
        self.show_current(editor, cx);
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
        let found = self.matches.get(self.current).cloned();
        let (Some(pattern), Some(found)) = (&self.pattern, found) else {
            return;
        };
        let text = editor.read(cx).text().to_string();
        let Some(replacement) = pattern.replacement(&text, &found, &template, limit) else {
            self.message = too_large("Replace", limit);
            return;
        };
        // The next match is looked for behind the text just put in.
        let after = found.start + replacement.len();
        editor.update(cx, |editor, cx| {
            editor.set_selected_range(found, cx);
            editor.replace(replacement, window, cx);
            editor.set_selected_range(after..after, cx);
        });
        self.refresh(editor, cx);
        self.message = "Replaced 1 match".into();
        self.show_current(editor, cx);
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
        let Some(pattern) = &self.pattern else { return };
        let template = self.replacement.read(cx).value().to_string();
        let text = editor.read(cx).text().to_string();
        let area = self.searched_part(&text, cx);
        let Some((changed, count)) = pattern.replace_all(&text, area.clone(), &template, limit)
        else {
            self.message = too_large("Replace All", limit);
            return;
        };
        if count > 0 {
            let end = area.end + changed.len() - text.len();
            let changed = changed.into();
            editor.update(cx, |editor, cx| exchange_all(editor, &changed, window, cx));
            if self.in_area {
                // The edit can reach beyond the lines.
                self.set_area(Some(area.start..end), editor, cx);
            }
        }
        self.refresh(editor, cx);
        self.message = match count {
            0 => "No matches to replace".into(),
            count => format!("Replaced {}", counted(count, "match")),
        };
    }

    /// Looks for `search` from now on.
    fn look_for(&mut self, search: Search, window: &mut Window, cx: &mut App) {
        self.options = search.options;
        (self.query).update(cx, |query, cx| query.set_value(search.query, window, cx));
    }

    /// What it looks for, if anything.
    fn search(&self, cx: &App) -> Option<Search> {
        let query = self.query.read(cx).value().to_string();
        (!query.is_empty()).then_some(Search {
            query,
            options: self.options,
        })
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

    /// What to search in: the text of a view if that has the keyboard, and else
    /// the active source.
    fn searched(&self) -> Option<Searched> {
        if let Some(prefix) = self.focused_text.as_deref() {
            return Some(Searched::Text(prefix.into()));
        }
        let active = self.platform.shell().active_document()?;
        Some(Searched::Document(active.id))
    }

    /// What to look for in `input`: the text that is selected in one line of it,
    /// or else what was searched last. What the last search found does not take
    /// its place.
    fn wanted(&self, input: &EditorState) -> Option<Search> {
        let last = self.last_search.clone();
        let selected = input.text().slice(input.selected_range()).to_string();
        let is_found = |last: &Search| last.finds(&selected);
        if selected.is_empty() || selected.contains('\n') || last.as_ref().is_some_and(is_found) {
            return last;
        }
        let options = last.map(|last| last.options).unwrap_or_default();
        Some(Search {
            query: options.query_of(&selected),
            options,
        })
    }

    /// Shows a bar in `mode` and gives it the keyboard. While its search field has
    /// that already, the query stays.
    pub(super) fn open_bar(&mut self, mode: BarMode, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.platform.shell().active_document();
        let searched = match mode {
            BarMode::Find => self.searched(),
            _ => active.map(|active| Searched::Document(active.id)),
        };
        let Some(searched) = searched else { return };
        let Some((input, bar)) = self.search_bar(&searched) else {
            return;
        };
        if mode == BarMode::Replace && !bar.editable {
            return;
        }
        let is_in_use = bar.is_searching() && bar.has_keyboard(window, cx);
        let wanted = (!is_in_use && mode != BarMode::GoToLine)
            .then(|| self.wanted(input.read(cx)))
            .flatten();
        let hint = if self.past_searches.is_empty() {
            "Find"
        } else {
            "Find (Up for earlier searches)"
        };
        let Some((_, bar)) = self.search_bar(&searched) else {
            return;
        };
        (bar.query).update(cx, |query, cx| query.set_placeholder(hint, window, cx));
        let lines = bar.selected_lines(input.read(cx));
        if mode == BarMode::GoToLine {
            bar.leave_area(&input, cx);
        } else if !is_in_use && (lines.is_some() || !bar.is_searching()) {
            bar.in_area = mode == BarMode::Replace && lines.is_some();
            bar.set_area(lines, &input, cx);
        }
        let height = bar.height();
        bar.mode = Some(mode);
        let taller = bar.height() - height;
        bar.message.clear();
        if let Some(wanted) = &wanted {
            bar.look_for(wanted.clone(), window, cx);
        }
        if mode == BarMode::GoToLine {
            bar.problem.clear();
            bar.mark(&input, cx);
            bar.line
                .update(cx, |line, cx| line.set_value("", window, cx));
        } else {
            bar.refresh(&input, cx);
        }
        bar.focus_field(window, cx);
        if wanted.is_some() {
            self.last_search = wanted;
        }
        self.keep_text_in_place(&searched, taller, cx);
        cx.notify();
    }

    /// Scrolls so that the text stays where it is while the bar above it grows by
    /// `taller`.
    fn keep_text_in_place(&self, searched: &Searched, taller: Pixels, cx: &mut Context<Self>) {
        let input = match searched {
            Searched::Document(id) => {
                let Some(editor) = self.source_editors.get(id) else {
                    return;
                };
                if let Some(review) = editor.place.review {
                    self.keep_review_in_place((editor.place.group, review), taller);
                    return;
                }
                &editor.input
            }
            Searched::Text(prefix) => match self.texts.get(&**prefix) {
                Some(text) => &text.input,
                None => return,
            },
        };
        input.update(cx, |state, cx| keep_in_place(state, taller, cx));
    }

    /// Goes to the next match of what was searched last, or to the one before,
    /// without a bar. If nothing was searched, looks for the word at the caret.
    /// An open bar goes on with its own query.
    pub(super) fn find_again(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(searched) = self.searched() else {
            return;
        };
        let Some((input, bar)) = self.search_bar(&searched) else {
            return;
        };
        if bar.is_searching() {
            self.step_search(&searched, forward, cx);
            return;
        }
        input.update(cx, |input, cx| input.focus(window, cx));
        let text = input.read(cx);
        let search = (self.last_search.clone())
            .or_else(|| self.wanted(text))
            .or_else(|| word_search(text));
        let Some(search) = search else {
            (self.platform.shell_mut()).set_status("There is no word at the caret to find");
            return;
        };
        self.last_search = Some(search.clone());
        self.remember(Some(search.clone()));
        let Some((_, bar)) = self.search_bar(&searched) else {
            return;
        };
        let query = search.query.clone();
        bar.look_for(search, window, cx);
        bar.refresh(&input, cx);
        bar.step(forward, &input, cx);
        let found = if !bar.problem.is_empty() {
            bar.problem.clone()
        } else if bar.matches.is_empty() {
            format!("No match for {query}")
        } else {
            let total = bar.matches.len();
            format!("Match {} of {total} for {query}", bar.current + 1)
        };
        self.reveal_match(&searched, cx);
        self.platform.shell_mut().set_status(found);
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
        let taller = -bar.height();
        let search = bar.search(cx).filter(|_| bar.is_searching());
        bar.mode = None;
        bar.leave_area(&input, cx);
        bar.mark(&input, cx);
        input.update(cx, |input, cx| input.focus(window, cx));
        self.keep_text_in_place(searched, taller, cx);
        self.remember(search);
        cx.notify();
    }

    /// Keeps `search` as the newest one that the bars can bring back.
    fn remember(&mut self, search: Option<Search>) {
        let Some(search) = search else { return };
        self.past_searches.retain(|past| *past != search);
        if self.past_searches.len() == MAX_PAST {
            self.past_searches.remove(0);
        }
        self.past_searches.push(search);
    }

    /// Brings back the search before the one in the bar, or the one after it.
    fn recall_search(
        &mut self,
        searched: &Searched,
        older: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, bar)) = self.search_bar(searched) else {
            return;
        };
        let present = bar.search(cx);
        let past = &self.past_searches;
        let at = past.iter().position(|past| Some(past) == present.as_ref());
        let index = match at {
            Some(at) if older => at.checked_sub(1),
            Some(at) => Some(at + 1),
            None if older => past.len().checked_sub(1),
            None => None,
        };
        let Some(search) = index.and_then(|index| past.get(index).cloned()) else {
            return;
        };
        if at.is_none() {
            self.remember(present);
        }
        if let Some((_, bar)) = self.search_bar(searched) {
            bar.look_for(search, window, cx);
            bar.focus_field(window, cx);
        }
        self.refresh_search(searched, true, cx);
    }

    /// Answers `A`, an arrow key in the search field, with an `older` or a newer search.
    fn on_recall<A>(
        searched: Searched,
        older: bool,
    ) -> impl Fn(&mut Self, &A, &mut Window, &mut Context<Self>) + 'static {
        move |this, _, window, cx| {
            this.recall_search(&searched, older, window, cx);
            cx.stop_propagation();
        }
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
        if !bar.is_searching() {
            return;
        }
        bar.refresh(&input, cx);
        if reveal {
            bar.message.clear();
            bar.show_current(&input, cx);
            if let Some(search) = bar.search(cx) {
                self.last_search = Some(search);
            }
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

    fn toggle_area(&mut self, searched: &Searched, cx: &mut Context<Self>) {
        if let Some((input, bar)) = self.search_bar(searched) {
            bar.toggle_area(&input, cx);
            self.refresh_search(searched, true, cx);
        }
    }

    fn step_search(&mut self, searched: &Searched, forward: bool, cx: &mut Context<Self>) {
        if let Some((input, bar)) = self.search_bar(searched) {
            bar.message.clear();
            bar.step(forward, &input, cx);
            let search = bar.search(cx);
            self.remember(search);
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
            let search = bar.search(cx);
            self.remember(search);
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
            let search = bar.search(cx);
            self.remember(search);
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
                let taller = -bar.height();
                bar.mode = None;
                bar.message.clear();
                self.keep_text_in_place(searched, taller, cx);
                // Sent before the cursor moves, so a history sees where it was.
                self.view_event(
                    &ViewTarget::Document(id),
                    ViewEvent::Jump(Some(point)),
                    window,
                    cx,
                );
                input.update(cx, |input, cx| {
                    input.set_cursor_position(editor_position(point), window, cx)
                });
            }
            Err(message) => {
                bar.message = message;
                bar.rejected = typed;
            }
        }
        cx.notify();
    }
}

/// A search for the word at the caret of `input`.
fn word_search(input: &EditorState) -> Option<Search> {
    let text = input.text().to_string();
    let word = word_at(&text, input.cursor())?;
    Some(Search {
        query: text[word].to_owned(),
        options: SearchOptions::default(),
    })
}

/// What the bar shows now, already read from the editor and its fields.
pub(super) struct BarView {
    searched: Searched,
    mode: BarMode,
    height: Pixels,
    options: SearchOptions,
    /// Whether only the selected lines are searched, and whether there are any.
    in_area: bool,
    has_area: bool,
    editable: bool,
    count: String,
    /// Whether anything was found.
    found: bool,
    message: String,
    /// Whether the message says what is wrong with the text in the bar.
    is_refused: bool,
    query: Entity<InputState>,
    replacement: Entity<InputState>,
    line: Entity<InputState>,
}

impl SearchBar {
    pub(super) fn view(
        &self,
        searched: Searched,
        editor: &EditorState,
        cx: &App,
    ) -> Option<BarView> {
        Some(BarView {
            searched,
            mode: self.mode?,
            height: self.height(),
            options: self.options,
            in_area: self.in_area,
            has_area: self.area(cx).is_some() || self.selected_lines(editor).is_some(),
            editable: self.editable,
            count: self.count(cx),
            found: !self.matches.is_empty(),
            is_refused: !self.problem.is_empty() || self.mode == Some(BarMode::GoToLine),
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
            height,
            options,
            in_area,
            has_area,
            editable,
            count,
            found,
            message,
            is_refused,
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
        // A button is disabled while something is `missing`.
        let probed =
            |part: &str, label: &str, selected: bool, missing: Option<&str>, on_click: Click| {
                let id = name(part);
                let button = (Button::new(eid(&id)).xsmall().ghost())
                    .selected(selected)
                    .disabled(missing.is_some())
                    .on_click(on_click);
                let probe = Probe::new(&id, Role::Button, label)
                    .selected(selected)
                    .disabled_reason(missing.map(str::to_owned));
                (button, probe.element(frame))
            };
        let button = |part: &str, label: &str, missing: Option<&str>, on_click: Click| {
            let (button, probe) = probed(part, label, false, missing, on_click);
            div()
                .relative()
                .flex_none()
                .child(button.label(label.to_owned()).tab_index(1))
                .child(probe)
        };
        // A button that shows an icon, and its label only in a tooltip.
        let icon = |part: &str,
                    icon: IconName,
                    label: &str,
                    selected: bool,
                    missing: Option<&str>,
                    on_click: Click| {
            let (button, probe) = probed(part, label, selected, missing, on_click);
            let tooltip = format!("{}.tooltip", name(part));
            let tip = match missing {
                Some(missing) => format!("{label}: {missing}"),
                None => label.to_owned(),
            };
            div()
                .id(eid(&tooltip))
                .relative()
                .flex_none()
                .child(button.icon(Icon::new(icon)).tab_index(2))
                .child(probe)
                .tooltip(probed_tooltip(tip, tooltip, frame))
        };
        // A button that does `run` to what is searched.
        let click = |run: fn(&mut Self, &Searched, &mut Window, &mut Context<Self>)| -> Click {
            let searched = searched.clone();
            Box::new(cx.listener(move |this, _: &ClickEvent, window, cx| {
                run(this, &searched, window, cx);
            }))
        };
        let text = |name: &str, label: &str, value: &str, is_wrong: bool| {
            div()
                .relative()
                .when(is_wrong, |div| div.text_color(tone(Tone::Error)))
                .child(value.to_owned())
                .child(
                    Probe::new(name, Role::Text, label)
                        .value(value)
                        .element(frame),
                )
        };
        let close = |part: &str| {
            let run = click(Self::close_bar);
            icon(part, IconName::X, "Close (Escape)", false, None, run)
        };
        let nothing = (!found).then_some("nothing was found");
        // The text of a program changes too much for lines of it to be kept.
        let area = matches!(searched, Searched::Document(_)).then(|| {
            icon(
                "find.selection",
                IconName::SquareDashedText,
                "In Selection",
                in_area,
                (!in_area && !has_area).then_some("select several lines first"),
                click(|this, searched, _, cx| this.toggle_area(searched, cx)),
            )
        });
        let older = Self::on_recall::<MoveUp>(searched.clone(), true);
        let newer = Self::on_recall::<MoveDown>(searched.clone(), false);
        let row = || div().h(px(ROW)).flex().flex_row().items_center().gap_2();
        let first = match mode {
            BarMode::GoToLine => row()
                .child(field(&line, &name("goto.line"), "Line"))
                .child(button("goto.go", "Go", None, click(Self::go_to_line)))
                .child(text(
                    &name("goto.message"),
                    "Go to Line message",
                    &message,
                    is_refused,
                ))
                .child(close("goto.close")),
            BarMode::Find | BarMode::Replace => row()
                .child(
                    field(&query, &name("find.query"), "Find")
                        .capture_action(cx.listener(older))
                        .capture_action(cx.listener(newer)),
                )
                .child(icon(
                    "find.case",
                    IconName::CaseSensitive,
                    "Match Case",
                    options.case_sensitive,
                    None,
                    click(|this, searched, _, cx| {
                        this.toggle_option(searched, |o| o.case_sensitive = !o.case_sensitive, cx)
                    }),
                ))
                .child(icon(
                    "find.word",
                    IconName::WholeWord,
                    "Whole Words",
                    options.whole_word,
                    None,
                    click(|this, searched, _, cx| {
                        this.toggle_option(searched, |o| o.whole_word = !o.whole_word, cx)
                    }),
                ))
                .child(icon(
                    "find.regex",
                    IconName::Regex,
                    "Regular Expression",
                    options.regex,
                    None,
                    click(|this, searched, _, cx| {
                        this.toggle_option(searched, |o| o.regex = !o.regex, cx)
                    }),
                ))
                .children(area)
                .child(icon(
                    "find.previous",
                    IconName::ArrowUp,
                    "Previous Match (Shift+Enter)",
                    false,
                    nothing,
                    click(|this, searched, _, cx| this.step_search(searched, false, cx)),
                ))
                .child(icon(
                    "find.next",
                    IconName::ArrowDown,
                    "Next Match (Enter)",
                    false,
                    nothing,
                    click(|this, searched, _, cx| this.step_search(searched, true, cx)),
                ))
                .child(text(&name("find.count"), "Matches", &count, !found).min_w(px(COUNT_WIDTH)))
                .child(text(
                    &name("find.message"),
                    "Find message",
                    &message,
                    is_refused,
                ))
                .child(close("find.close")),
        };
        let replace_row = (mode == BarMode::Replace && editable).then(|| {
            row()
                .child(field(
                    &replacement,
                    &name("find.replacement"),
                    "Replace with",
                ))
                .child(button(
                    "find.replace",
                    "Replace",
                    nothing,
                    click(Self::replace_match),
                ))
                .child(button(
                    "find.replace-all",
                    "Replace All",
                    nothing,
                    click(Self::replace_all_matches),
                ))
        });
        // Tab goes through the fields first, then to what they are for.
        div()
            .tab_group()
            .flex_none()
            .h(height)
            .flex()
            .flex_col()
            .gap(px(ROOM))
            .px_2()
            .py(px(ROOM))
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
