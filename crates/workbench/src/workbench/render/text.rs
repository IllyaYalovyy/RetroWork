//! Lines of text, such as the output of a program.
//!
//! They are in an editor that takes no typing, so that they can be selected,
//! copied, searched and scrolled in both directions. The editor gets only what
//! was added to a log or dropped from it, and colours only for the lines near
//! the ones on the screen.

use super::*;
use crate::workbench::{
    find::{SearchBar, Searched},
    sources::scroll_to_caret,
};
use gpui::{
    AvailableSpace, CursorStyle, HighlightStyle, Hsla, UnderlineStyle,
    component::{
        Sizable as _,
        input::{
            Editor, EditorState, Enter, RopeExt as _, TextDecoration, TextDecorationCollection,
        },
    },
    point,
};
use retrowork_platform::{
    MenuContext, TextLine, TextPoint, UnseenLine,
    places::{NamedFiles, addresses_in, name_and_place, places_in},
};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
};

/// How many lines before and after those on the screen have their colours
/// ready. A page further than this has them one frame later.
const LINES_AROUND: usize = 100;

/// How many empty rows follow the text, so that the horizontal scroll bar does
/// not cover its last line.
const ROWS_BELOW: usize = 1;

/// A scroll position after the end of every text.
const AFTER_END: Pixels = gpui::px(-1e9);

/// The most text that the undo history of an editor may keep, though nobody
/// can undo here.
const MAX_RECORDED: usize = 1024 * 1024;

/// The most characters of the selection that automation sees.
const MAX_VALUE: usize = 1024;

/// The lines of text of one view, by which they can be drawn again.
pub(in crate::workbench) struct ShownText {
    pub(in crate::workbench) input: Entity<EditorState>,
    pub(in crate::workbench) bar: SearchBar,
    target: ViewTarget,
    /// The log that the editor has the lines of. They are counted from the
    /// first one that the log ever got.
    log: Option<u64>,
    lines: Range<usize>,
    unfinished: Vec<TextLine>,
    /// How much text the undo history of the editor has.
    recorded: usize,
    /// What was selected when the text was last drawn.
    selection: Range<usize>,
    colors: TextDecorationCollection,
    colored: Option<Colored>,
    /// The places that these rows name.
    places: Rc<[Place]>,
    /// Where the files are that the text names.
    folder: Option<PathBuf>,
    soft_wrap: bool,
    /// The last request to go to a line that was followed.
    revealed: Option<u64>,
    files: Rc<RefCell<NamedFiles>>,
}

/// The rows that have their colours and links.
struct Colored {
    rows: Range<usize>,
    /// The theme that these are for.
    theme: u32,
    /// What was known about the files.
    files: u64,
}

/// What makes the lines of a log out of the text that shows it so far.
struct Growth {
    /// How many of the first lines are gone.
    gone: usize,
    /// The byte after the last line that stays as it is.
    from: usize,
    /// What follows there.
    added: String,
}

/// A place in a file or a web page that a line of text names.
#[derive(Clone)]
struct Place {
    row: usize,
    /// Tells the places of one row apart.
    number: usize,
    /// The bytes of the whole text that name the place.
    range: Range<usize>,
    target: Target,
}

#[derive(Clone)]
enum Target {
    File(PathBuf, TextPoint),
    Page(String),
}

impl ShownText {
    fn new(
        prefix: &str,
        target: ViewTarget,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) -> Self {
        let input = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .soft_wrap(false)
                .active_line_only_when_focused(true)
                .scroll_beyond_last_line(Some(ROWS_BELOW))
                // The workbench has its own search bar.
                .searchable(false)
        });
        let colors = input.update(cx, |input, cx| {
            input.create_decorations_collection(Vec::new(), cx)
        });
        Self {
            bar: SearchBar::new(Searched::Text(prefix.into()), window, cx),
            input,
            target,
            log: None,
            lines: 0..0,
            unfinished: Vec::new(),
            recorded: 0,
            selection: 0..0,
            colors,
            colored: None,
            places: Rc::from([]),
            folder: None,
            soft_wrap: false,
            revealed: None,
            files: Rc::default(),
        }
    }

    /// Whether the text or its search bar has the keyboard.
    fn has_keyboard(&self, window: &Window, cx: &App) -> bool {
        self.input.read(cx).focus_handle(cx).is_focused(window) || self.bar.has_keyboard(window, cx)
    }

    /// Whether new lines scroll into view: the end is on the screen, and the
    /// user is not at work in the text before it.
    fn follows(&self, window: &Window, cx: &App) -> bool {
        let state = self.input.read(cx);
        let height = f64::from(f32::from(state.input_bounds().size.height));
        let below = state.content_height_f64() + state.scroll_y_f64() - height;
        let end = state.text().len();
        below < f64::from(scaled((ROWS_BELOW as f32 + 0.5) * ROW_HEIGHT))
            && (state.selected_range() == (end..end) || !self.has_keyboard(window, cx))
    }

    /// Brings the text and its colours up to date with `model`.
    fn sync(&mut self, model: &TextModel, window: &mut Window, cx: &mut App) {
        if self.soft_wrap != model.soft_wrap {
            self.soft_wrap = model.soft_wrap;
            self.input.update(cx, |input, cx| {
                input.set_soft_wrap(model.soft_wrap, window, cx);
            });
        }
        let log = &model.lines;
        let lines = log.dropped()..log.dropped() + log.len();
        let is_same = self.log == Some(log.id())
            && self.lines == lines
            && self.unfinished == model.unfinished;
        let on_screen = self.input.read(cx).visible_row_range().unwrap_or_default();
        let rows = if is_same {
            on_screen
        } else if let Some(growth) = self.growth(model, cx) {
            self.grow(growth, on_screen, window, cx)
        } else {
            self.replace(model, on_screen, window, cx)
        };
        if !is_same {
            self.log = Some(log.id());
            self.lines = lines;
            self.unfinished.clone_from(&model.unfinished);
        }
        if self.folder != model.folder {
            self.folder.clone_from(&model.folder);
            let folder = self.folder.as_deref().unwrap_or(Path::new(""));
            self.files.borrow_mut().look_in(folder);
        }
        self.color(model, rows, !is_same, cx);
        self.reveal(model, window, cx);
        self.selection = self.input.read(cx).selected_range();
    }

    /// Goes to the line that `model` asks for, once for each request.
    fn reveal(&mut self, model: &TextModel, window: &mut Window, cx: &mut App) {
        let Some(reveal) = model.reveal.filter(|it| self.revealed != Some(it.serial)) else {
            return;
        };
        self.input.update(cx, |state, cx| {
            if state.line_height().is_none() {
                // How many rows the lines above it take is known after the first layout.
                return window.request_animation_frame();
            }
            self.revealed = Some(reveal.serial);
            let start = state.text().line_start_offset(reveal.point.line - 1);
            state.set_selected_range(start..start, cx);
            scroll_to_caret(state, 0, cx);
        });
    }

    /// How the text of `model` comes out of the one shown, or `None` when it
    /// has nothing to do with it.
    fn growth(&self, model: &TextModel, cx: &App) -> Option<Growth> {
        let (text, log) = (self.input.read(cx).text(), &model.lines);
        if self.log? != log.id() {
            // A view may put its log together again for each frame.
            let all = joined(log.iter().chain(&model.unfinished));
            return Some(Growth {
                gone: 0,
                from: text.len(),
                added: all.strip_prefix(&text.to_string())?.to_owned(),
            });
        }
        let gone = log.dropped() - self.lines.start;
        if self.lines.is_empty() && gone == 0 {
            // All the lines so far could still change.
            return Some(Growth {
                gone,
                from: 0,
                added: joined(log.iter().chain(&model.unfinished)),
            });
        }
        let kept = self
            .lines
            .len()
            .checked_sub(gone)
            .filter(|kept| *kept > 0)?;
        let mut added = joined(log.range(kept..).chain(&model.unfinished));
        if log.len() + model.unfinished.len() > kept {
            added.insert(0, '\n');
        }
        Some(Growth {
            gone,
            from: text.line_end_offset(self.lines.len() - 1),
            added,
        })
    }

    /// Shows the lines of `model` from their end. Returns the rows that will be
    /// on the screen.
    fn replace(
        &mut self,
        model: &TextModel,
        on_screen: Range<usize>,
        window: &mut Window,
        cx: &mut App,
    ) -> Range<usize> {
        self.files.borrow_mut().look_again();
        self.recorded = 0;
        self.input.update(cx, |state, cx| {
            let text = joined(model.lines.iter().chain(&model.unfinished));
            state.set_value(text, window, cx);
            let end = state.text().len();
            state.set_selected_range(end..end, cx);
            state.set_scroll_offset(point(px(0.), AFTER_END), cx);
        });
        self.bar.text_changed(&self.input, cx);
        self.last_rows(&on_screen, cx)
    }

    /// Changes the text to what `growth` makes of it. The lines on the screen
    /// stay where they are, or new ones scroll into view. Returns the rows that
    /// will be on the screen.
    fn grow(
        &mut self,
        growth: Growth,
        on_screen: Range<usize>,
        window: &mut Window,
        cx: &mut App,
    ) -> Range<usize> {
        let Growth { gone, from, added } = growth;
        if gone == 0 && added.is_empty() && from == self.input.read(cx).text().len() {
            return on_screen;
        }
        let follows = self.follows(window, cx);
        self.input.update(cx, |state, cx| {
            let (selection, reversed) = (state.selected_range(), state.is_selection_reversed());
            let mut scroll = state.scroll_offset();
            let end = state.text().len();
            let dropped = state.text().line_start_offset(gone);

            self.recorded += dropped + (end - from) + added.len();
            if self.recorded > MAX_RECORDED {
                self.recorded = 0;
                let kept = state.text().slice(dropped..from).to_string();
                state.set_value(kept + &added, window, cx);
            } else {
                // The end first, which leaves the start in its place.
                exchange(state, from..end, added, window, cx);
                exchange(state, 0..dropped, String::new(), window, cx);
            }

            let length = state.text().len();
            let selected = if selection == (end..end) {
                length..length
            } else {
                let moved = |offset: usize| offset.saturating_sub(dropped).min(length);
                moved(selection.start)..moved(selection.end)
            };
            state.set_selected_range_with_direction(selected, reversed, cx);
            if follows {
                scroll.y = AFTER_END;
            } else if selection == self.selection {
                scroll.y = (scroll.y + px(gone as f32 * ROW_HEIGHT)).min(px(0.));
            } else {
                // The editor scrolls to the caret that the user just moved.
                return;
            }
            state.set_scroll_offset(scroll, cx);
        });
        self.bar.text_changed(&self.input, cx);
        if follows {
            self.last_rows(&on_screen, cx)
        } else {
            on_screen.start.saturating_sub(gone)..on_screen.end.saturating_sub(gone)
        }
    }

    /// The last rows of the text, as many as `on_screen` has.
    fn last_rows(&self, on_screen: &Range<usize>, cx: &App) -> Range<usize> {
        let count = self.input.read(cx).text().lines_len();
        count.saturating_sub(on_screen.len())..count
    }

    /// Gives `rows` and the ones around them their colours, unless they have
    /// them. Also finds the places that these name.
    fn color(&mut self, model: &TextModel, rows: Range<usize>, is_new: bool, cx: &mut App) {
        let theme = theme_changes();
        if (self.colored.as_ref()).is_some_and(|colored| colored.theme != theme) {
            self.colored = None;
            self.bar.mark(&self.input, cx);
        }
        let files = self.files.borrow().changes();
        let has_colors = (self.colored.as_ref()).is_some_and(|colored| {
            colored.files == files
                && colored.rows.start <= rows.start
                && rows.end <= colored.rows.end
        });
        if has_colors && !is_new {
            return;
        }
        let count = model.lines.len() + model.unfinished.len();
        let end = (rows.end + LINES_AROUND).min(count);
        let rows = rows.start.saturating_sub(LINES_AROUND).min(end)..end;
        let (mut colors, mut places) = (Vec::new(), Vec::new());
        let mut start = self.input.read(cx).text().line_start_offset(rows.start);
        let lines = model.lines.iter().chain(&model.unfinished);
        self.files.borrow_mut().begin();
        for (row, line) in lines.enumerate().take(rows.end).skip(rows.start) {
            colors.extend(looks(line, start).map(|(part, look)| TextDecoration::new(part, look)));
            places.extend(self.places(row, start, &line.text));
            start += line.text.len() + 1;
        }
        let underline = HighlightStyle {
            underline: Some(UnderlineStyle {
                thickness: gpui::px(1.),
                color: Some(theme::text_muted().into()),
                wavy: false,
            }),
            ..Default::default()
        };
        colors.extend(
            (places.iter())
                .map(|place: &Place| TextDecoration::new(place.range.clone(), underline)),
        );
        self.colors.set(colors, cx);
        self.places = places.into();
        self.colored = Some(Colored { rows, theme, files });
    }

    /// The places that `text` names, which is the line `row` and starts at the
    /// byte `start` of the whole text. Those in files are left out until it is known
    /// that there are such files.
    fn places(&self, row: usize, start: usize, text: &str) -> Vec<Place> {
        let mut known = self.files.borrow_mut();
        let named = self.folder.is_some().then(|| places_in(text));
        let files = named.into_iter().flatten().filter_map(|part| {
            let (name, point) = name_and_place(&text[part.clone()]);
            Some((part, Target::File(known.file(name)?, point?)))
        });
        let pages = addresses_in(text).map(|part| {
            let address = text[part.clone()].to_owned();
            (part, Target::Page(address))
        });
        (files.chain(pages).enumerate())
            .map(|(number, (part, target))| Place {
                row,
                number,
                range: start + part.start..start + part.end,
                target,
            })
            .collect()
    }

    /// The place under the caret, or else the first one in its line.
    fn place_at_caret(&self, cx: &App) -> Option<Place> {
        let state = self.input.read(cx);
        let caret = state.cursor();
        let row = state.text().offset_to_point(caret).row;
        let start = state.text().line_start_offset(row);
        let line = state.text().slice_line(row).to_string();
        let mut places = self.places(row, start, &line);
        let under = (places.iter())
            .position(|place| (place.range.start..=place.range.end).contains(&caret));
        (!places.is_empty()).then(|| places.swap_remove(under.unwrap_or(0)))
    }
}

/// How the parts of `line` look, which starts at the byte `start` of a text.
/// The program that printed the line decides over its tone.
pub(super) fn looks(
    line: &TextLine,
    start: usize,
) -> impl Iterator<Item = (Range<usize>, HighlightStyle)> {
    let whole = (line.tone != Tone::Normal).then(|| {
        let color = Hsla::from(theme::tone(line.tone));
        (start..start + line.text.len(), color.into())
    });
    let parts = line.styles.iter().map(move |(part, style)| {
        let part = start + part.start..start + part.end;
        (part, theme::printed(*style))
    });
    whole.into_iter().chain(parts)
}

/// The texts of `lines` with a line break between each two of them.
pub(super) fn joined<'a>(lines: impl Iterator<Item = &'a TextLine>) -> String {
    let mut text = String::new();
    for (index, line) in lines.enumerate() {
        if index > 0 {
            text.push('\n');
        }
        text.push_str(&line.text);
    }
    text
}

/// Puts `text` in the place of the bytes `range`.
fn exchange(
    state: &mut EditorState,
    range: Range<usize>,
    text: String,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) {
    if !range.is_empty() || !text.is_empty() {
        state.set_selected_range(range, cx);
        state.replace(text, window, cx);
    }
}

impl Workbench {
    /// The lines of `model` below their header, or why there are none.
    pub(super) fn render_text(
        &mut self,
        prefix: String,
        target: ViewTarget,
        model: TextModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let header = (model.header.clone()).map(|line| self.text_header(&prefix, line));
        let body = if model.lines.is_empty() && model.unfinished.is_empty() {
            self.hint(&prefix, &model.empty_hint)
        } else {
            self.render_lines(&prefix, target, &model, window, cx)
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(header)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    /// The lines of `model`, with the search bar above them when it is open.
    fn render_lines(
        &mut self,
        prefix: &str,
        target: ViewTarget,
        model: &TextModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut text = (self.texts.remove(prefix))
            .unwrap_or_else(|| ShownText::new(prefix, target, window, cx));
        text.sync(model, window, cx);
        self.find_files(&text);
        let searched = Searched::Text(prefix.into());
        let input = text.input.clone();
        let state = input.read(cx);
        let bar = text.bar.view(searched.clone(), state, cx);
        let selected: String = state.selected_text().chars().take(MAX_VALUE).collect();
        let focused = state.focus_handle(cx).is_focused(window);
        let over = self.over_lines(prefix, &text, &model.unseen, cx);
        self.texts.insert(prefix.to_owned(), text);

        let bar = bar.map(|bar| Self::render_bar(&self.frame, prefix, bar, window, cx));
        let [of_enter, of_menu] = [(); 2].map(|()| prefix.to_owned());
        let workbench = cx.weak_entity();
        let editor = Editor::new(&input)
            .xsmall()
            .line_height(px(ROW_HEIGHT))
            .text_size(px(FONT_SIZE - 0.5))
            .readonly(true)
            .appearance(false)
            .bordered(false)
            // As in a source editor, the empty menu returned here keeps the
            // component's own one hidden.
            .context_menu(move |empty, window, cx| {
                let _ = workbench.update(cx, |this, cx| {
                    this.text_right_clicked(&of_menu, window, cx);
                });
                empty
            })
            .h(gpui::relative(1.));
        div()
            .size_full()
            .flex()
            .flex_col()
            .on_action(cx.listener(Self::on_escape(searched)))
            .children(bar)
            .child(
                sources::reading_keys(div().relative().flex_1().min_h_0(), &input)
                    .capture_action(cx.listener(move |this, _: &Enter, window, cx| {
                        let text = this.texts.get(&of_enter);
                        if let Some(place) = text.and_then(|text| text.place_at_caret(cx)) {
                            this.open_place(&of_enter, &place, window, cx);
                        }
                    }))
                    .child(editor)
                    .child(over)
                    .child(
                        Probe::new(format!("{prefix}.lines"), Role::TextField, "Lines")
                            .value(selected)
                            .focused(focused)
                            .element(&self.frame),
                    ),
            )
            .into_any_element()
    }

    /// Has somebody look for the files that `text` names. They become links when the
    /// window is drawn after the answer.
    fn find_files(&self, text: &ShownText) {
        let question = text.files.borrow_mut().question();
        if let Some(question) = question {
            let (files, folder) = (Rc::clone(&text.files), question.folder.clone());
            let host = self.platform.host();
            (host.ask(question, move |found, _| {
                files.borrow_mut().learn(&folder, found)
            }))
            .detach();
        }
    }

    /// What lies over the lines of `text`: a button on each place, and what
    /// automation sees of the lines. Tells the view which of the lines `unseen`
    /// are on the screen.
    fn over_lines(
        &self,
        prefix: &str,
        text: &ShownText,
        unseen: &[UnseenLine],
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colored = (text.colored.as_ref()).map_or(0..0, |colored| colored.rows.clone());
        let (input, places) = (text.input.clone(), Rc::clone(&text.places));
        let (frame, workbench) = (Rc::clone(&self.frame), cx.weak_entity());
        let prefix = prefix.to_owned();
        let (view, unseen) = (text.target.clone(), unseen.to_vec());
        // The editor publishes its geometry in prepaint, before this sibling.
        canvas(
            move |_, window, cx| {
                let state = input.read(cx);
                let viewport = state.input_bounds();
                let rows = state.visible_row_range().unwrap_or_default();
                if rows.start < colored.start || colored.end < rows.end {
                    // The text was scrolled past the lines with colours.
                    window.request_animation_frame();
                }
                for row in rows.clone() {
                    if let Some(bounds) = state.row_bounds(row) {
                        let line = state.text().slice_line(row).to_string();
                        Probe::new(format!("{prefix}.line.{row}"), Role::Text, line)
                            .record(&frame, bounds, viewport);
                    }
                }
                let is_seen = |line: &UnseenLine| {
                    state.row_bounds(line.row).is_some_and(|bounds| {
                        // Of a line that goes on in further rows, the first one is enough.
                        let end = bounds.top() + px(ROW_HEIGHT);
                        viewport.top() <= bounds.top() && end <= viewport.bottom()
                    })
                };
                let seen: Vec<_> = unseen.into_iter().filter(is_seen).collect();
                let caret = state.cursor();
                if let Some(bounds) = state.range_to_bounds(&(caret..caret)) {
                    Probe::new(format!("{prefix}.caret"), Role::Text, "Caret")
                        .record(&frame, bounds, viewport);
                }
                let mut buttons = Vec::new();
                for place in places.iter().filter(|place| rows.contains(&place.row)) {
                    let bounds = (state.range_to_bounds(&place.range))
                        .map(|bounds| bounds.intersect(&viewport))
                        .filter(|bounds| !bounds.is_empty());
                    let Some(bounds) = bounds else {
                        continue;
                    };
                    let name = state.text().slice(place.range.clone()).to_string();
                    let id = place.id(&prefix);
                    Probe::new(id.clone(), Role::Button, name).record(&frame, bounds, viewport);
                    let (workbench, prefix, place) =
                        (workbench.clone(), prefix.clone(), place.clone());
                    let button = div()
                        .id(eid(id))
                        .size_full()
                        .cursor(CursorStyle::PointingHand)
                        .on_click(move |_, window, cx| {
                            let _ = workbench.update(cx, |this, cx| {
                                this.place_clicked(&prefix, &place, window, cx);
                            });
                        });
                    buttons.push((bounds, button.into_any_element()));
                }
                if !seen.is_empty() {
                    window.defer(cx, move |window, cx| {
                        let _ = workbench.update(cx, |this, cx| {
                            for UnseenLine { id, .. } in seen {
                                this.view_event(&view, ViewEvent::LineSeen(id), window, cx);
                            }
                        });
                    });
                }
                for (bounds, button) in &mut buttons {
                    let space = bounds.size.map(AvailableSpace::Definite);
                    button.prepaint_as_root(bounds.origin, space, window, cx);
                }
                buttons
            },
            |_, mut buttons, window, cx| {
                for (_, button) in &mut buttons {
                    button.paint(window, cx);
                }
            },
        )
        .absolute()
        .inset_0()
    }

    /// Goes to a place that was clicked. The press also moved the caret of the
    /// text. When it selected something instead, that was not a click.
    fn place_clicked(
        &mut self,
        prefix: &str,
        place: &Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let has_selection = (self.texts.get(prefix))
            .is_none_or(|text| !text.input.read(cx).selected_range().is_empty());
        if !has_selection && !self.dialog_open {
            self.open_place(prefix, place, window, cx);
        }
    }

    /// Shows a web page in the browser. The view shows a place in a file.
    fn open_place(
        &mut self,
        prefix: &str,
        place: &Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.texts.get(prefix).map(|text| text.target.clone()) else {
            return;
        };
        self.activated(&place.id(prefix));
        match place.target.clone() {
            Target::File(file, point) => {
                self.view_event(&view, ViewEvent::OpenPlace(file, point), window, cx);
            }
            Target::Page(address) => {
                let shell = self.platform.shell_mut();
                shell.ask_desktop(DesktopRequest::Browse(address));
                self.after_change(window, cx);
            }
        }
    }

    /// Gives the keyboard to the text of a docked view if there is any, or to the
    /// changes that it shows, also when that is about to be drawn for the first
    /// time.
    pub(in crate::workbench) fn enter_text(
        &mut self,
        view: ViewId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let has_text = match self.platform.view_content(&view) {
            Some(ViewContent::Text(model) | ViewContent::InputText(model, _)) => {
                !model.lines.is_empty() || !model.unfinished.is_empty()
            }
            Some(ViewContent::EditPreview(files)) => {
                return self.enter_edit_preview(files, window, cx);
            }
            _ => false,
        };
        if !has_text {
            return;
        }
        let prefix = format!("view.{view}");
        let text = (self.texts.entry(prefix.clone()))
            .or_insert_with(|| ShownText::new(&prefix, ViewTarget::View(view), window, cx));
        text.input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Opens the menu of the text at the pointer. The editor has already moved
    /// its caret there, unless the click was inside the selection.
    fn text_right_clicked(&mut self, prefix: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open || self.path_prompt.is_some() || !self.texts.contains_key(prefix) {
            return;
        }
        self.menu_target = None;
        // Whether Copy is available depends on it before the next frame tells.
        self.report_keyboard(window, cx);
        let position = window.mouse_position();
        self.open_context_menu(MenuContext::Text, position, None, window, cx);
    }

    /// Tells the platform which dock has the keyboard, and whether a view's text has it.
    /// An open menu or dialog acts for what had it before, and gives it back.
    pub(in crate::workbench) fn report_keyboard(&mut self, window: &Window, cx: &App) {
        let shell = self.platform.shell_mut();
        if self.menu.is_some() || self.dialog_open {
            shell.set_keyboard(self.keyboard_dock, true);
            return;
        }
        let focused = (self.texts.iter()).find(|(_, text)| text.has_keyboard(window, cx));
        self.focused_text = focused.map(|(prefix, _)| prefix.clone());
        shell.set_text_focused(focused.is_some());
        let mut docks = self.dock_focus.iter();
        self.keyboard_dock = docks
            .find(|(_, focus)| focus.contains_focused(window, cx))
            .map(|(dock, _)| *dock);
        // Whatever else has the keyboard, such as a terminal, may take text.
        let takes_text = !(focused.is_some_and(|(_, text)| !text.bar.has_keyboard(window, cx))
            || self
                .trees
                .values()
                .any(|tree| tree.focus.is_focused(window))
            || self.focused_component_table(window, cx).is_some());
        let shell = self.platform.shell_mut();
        shell.set_keyboard(self.keyboard_dock, takes_text);
    }
}

impl Place {
    /// The automation id of the place in the text drawn with `prefix`.
    fn id(&self, prefix: &str) -> String {
        format!("{prefix}.place.{}.{}", self.row, self.number)
    }
}
