//! A review of changed files: all of them in one scroll, each open for
//! editing beside the text it is compared with.
//!
//! The working text of a file is shown by the editor of its document, so
//! typing, undo, completion, diagnostics and find work as they do in a tab.
//! The review places the lines of both texts on common rows and gives the
//! editors blank rows and hidden lines to match. Each editor is only as tall
//! as the part of its file that is in view, and the review scrolls them all
//! together.

mod chrome;
mod commands;
mod conflicts;
mod dressing;
mod file;
mod old_lines;
pub(crate) mod sides;
mod stack;

use std::{path::Path, sync::Arc};

use gpui::{
    HitboxBehavior, ScrollDelta, ScrollEvent,
    component::{
        ActiveTheme as _, ElementExt as _,
        input::{Editor, Position, RopeExt as _},
        scroll::Scrollbar,
    },
    point,
};
use retrowork_platform::{
    DocumentId, GroupId, SourceLanguages, SourceModel, SourceStyle,
    changes::Sides,
    document_session::DocumentSession,
    review::{BaseKind, FileChange, MovedCode, MovedPart, ReviewEvent, ReviewFile, ReviewModel},
};

use super::{
    find::Searched,
    render::DocumentView,
    sources::{Place, place_caret, row_height, signal},
    *,
};
pub(super) use dressing::Dressing;
use dressing::{ColoredRange, Look};
use file::{ChangeId, FileView, OldText, Panes};
use old_lines::{OldSource, old_lines};
use stack::{Section, Slice, StackScroll, gap, header_height, in_window, stack};

/// The width from which both texts are beside each other, unless the user
/// chose otherwise.
const SPLIT_WIDTH: f32 = 1000.;
/// Width of the strip that has the controls of each change.
const STRIP: f32 = 48.;
/// How much wider it is when it has to tell how often edits repeat.
const REPEATS: f32 = 30.;
/// How much wider it is when it has to tell what the tests say without a change.
const TRIED: f32 = 20.;
/// Width of the part of it that leads to the other place of code that moved.
const MOVED: f32 = 22.;
/// How many changes have to make the same edit until only one is shown.
const MIN_REPEATS: usize = 3;
/// Width of the scrollbar and the marks of the changes beside it.
const SCROLLBAR: f32 = 14.;
/// Rows that stay visible around the caret when the review follows it.
const CARET_MARGIN: f64 = 2.;
/// Where an editor waits that has the keyboard but no rows in view.
const PARKED: f32 = -10_000.;
/// The least saturation of the colours of changes.
const LIVELY: f32 = 0.65;

/// A review in one editor group.
pub(super) type ReviewKey = (GroupId, DocumentId);

/// What the workbench keeps of a review while it is open.
pub(super) struct ReviewView {
    /// Has the keyboard while no file of the review has it.
    focus: FocusHandle,
    scroll: StackScroll,
    files: HashMap<String, FileView>,
    /// The files of the last frame, in their order, and where they were.
    order: Vec<String>,
    sections: Vec<Section>,
    /// The commit whose changes the last frame showed, if it was only one.
    commit: Option<String>,
    /// The files among which code that moved was looked for.
    searched: Vec<Arc<ReviewFile>>,
    row_height: f64,
    /// How the user wants to see the texts, as of the last frame. Without a choice
    /// the width decides.
    sides: Option<Sides>,
    /// Whether all unchanged lines are shown.
    unchanged: bool,
    goal: Option<Goal>,
    /// Where the user is.
    spot: Option<Spot>,
    /// The caret as the last frame showed it.
    caret: Option<(DocumentId, Range<usize>, usize)>,
    /// The last request of the model to go to a file.
    revealed: Option<u64>,
    _focused: Subscription,
}

/// A line of a file, in its working text or in the old text of a deleted file.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Spot {
    file: String,
    line: usize,
    /// The line of the older text beside it that the user went to.
    old: Option<usize>,
}

/// A place that the user asked to go to. The caret follows as soon as the
/// file is open.
struct Goal {
    file: String,
    /// The line to go to, or the first change of the file.
    line: Option<usize>,
    /// The line of the older text beside it to bring into view.
    old: Option<usize>,
    /// Whether the review was scrolled there.
    shown: bool,
}

impl Goal {
    fn new(file: String, line: Option<usize>) -> Self {
        Self {
            file,
            line,
            old: None,
            shown: false,
        }
    }
}

/// What is at the top of the window, to keep it there when heights change.
struct Anchor {
    file: String,
    /// A line of the old text; without it the offset is from the header.
    line: Option<usize>,
    offset: f64,
}

/// The document of a file, as far as it is open.
enum Working {
    /// It is not needed, was not asked for or is being read.
    Waiting,
    /// It could not be read, for this reason.
    Failed(String),
    Open(Box<(DocumentView, SourceModel)>),
}

impl Working {
    fn open(&self) -> Option<&(DocumentView, SourceModel)> {
        match self {
            Self::Open(open) => Some(open),
            _ => None,
        }
    }

    fn session(&self) -> Option<&DocumentSession> {
        self.open()?.1.editing.as_ref()
    }
}

/// What one frame of a review is drawn from.
struct Drawn<'a> {
    key: ReviewKey,
    /// The prefix of the ids of the controls.
    prefix: String,
    model: &'a ReviewModel,
    /// The documents of the files, in their order.
    documents: Vec<Working>,
    row_height: Pixels,
    /// Width of the files.
    width: f32,
    /// Width of the strip with the controls of the changes.
    strip: f32,
    /// Width of its part that tells what the tests say without a change, or
    /// zero if nothing is known of that.
    tried: f32,
    /// Width of its part that leads to the other place of code that moved, or
    /// zero if none did.
    moved: f32,
}

impl ReviewView {
    /// A view of the review `host`, which is the active document while its own
    /// part of the window has the keyboard.
    fn new(host: DocumentId, window: &mut Window, cx: &mut Context<Workbench>) -> Self {
        let focus = cx.focus_handle();
        let focused = cx.on_focus(&focus, window, move |this, window, cx| {
            if this.shutdown.is_none() {
                this.platform.focus_held_document(host, None);
                this.after_change(window, cx);
            }
        });
        Self {
            focus,
            scroll: StackScroll::default(),
            files: HashMap::new(),
            order: Vec::new(),
            sections: Vec::new(),
            commit: None,
            searched: Vec::new(),
            row_height: 1.,
            sides: None,
            unchanged: false,
            goal: None,
            spot: None,
            caret: None,
            revealed: None,
            _focused: focused,
        }
    }

    /// Lets the changes that make the same edit be hidden, apart from the first
    /// one. It has the same check as they have.
    fn find_repeats(&mut self) {
        let mut places: HashMap<_, Vec<ChangeId>> = HashMap::new();
        for (index, id) in self.order.iter().enumerate() {
            for (change, edit, checked) in self.files[id].whole_edits() {
                let places = places.entry((edit, checked)).or_default();
                places.push((index, change));
            }
        }
        let mut repeats = vec![BTreeMap::new(); self.order.len()];
        for places in places.values().filter(|places| places.len() >= MIN_REPEATS) {
            for (index, change) in &places[1..] {
                repeats[*index].insert(*change, places[0]);
            }
        }
        for (id, repeats) in self.order.iter().zip(repeats) {
            if let Some(file) = self.files.get_mut(id) {
                file.set_repeats(repeats);
            }
        }
    }

    /// Finds the code that changes only took to another place, by the texts on
    /// disk, unless it was looked for in the same ones.
    fn find_moved(&mut self, model: &ReviewModel) {
        let files = model.files.iter().chain(&model.reviewed);
        if self.searched.iter().eq(files.clone()) {
            return;
        }
        self.searched = files.cloned().collect();
        for (file, moved) in model.files.iter().zip(model.moved_code()) {
            if let Some(file) = self.files.get_mut(&file.id) {
                file.set_moved(moved);
            }
        }
    }

    /// Tells each change which hidden ones it stands for.
    fn count_repeats(&mut self) {
        let mut stands_for = vec![BTreeMap::<_, Vec<_>>::new(); self.order.len()];
        for (index, id) in self.order.iter().enumerate() {
            for (change, (file, first)) in self.files[id].hidden_changes() {
                stands_for[file]
                    .entry(first)
                    .or_default()
                    .push((index, change));
            }
        }
        for (id, stands_for) in self.order.iter().zip(stands_for) {
            if let Some(file) = self.files.get_mut(id) {
                file.stands_for = stands_for;
            }
        }
    }

    /// How the texts are shown.
    fn sides(&self) -> Sides {
        self.sides
            .unwrap_or(if self.scroll.width() < scaled(SPLIT_WIDTH) {
                Sides::Unified
            } else {
                Sides::Split
            })
    }

    /// Scrolls down by `lines`, or up by so many less than none.
    pub(super) fn scroll_by(&self, lines: i32) {
        let way = f64::from(lines) * self.row_height;
        self.scroll.set_top(self.scroll.top() + way);
    }

    /// What is at the top of the window, by the places of the last frame.
    fn anchor(&self) -> Option<Anchor> {
        let top = self.scroll.top();
        let index = (self.sections.iter()).rposition(|section| section.top <= top)?;
        let id = self.order[index].clone();
        let offset = top - self.sections[index].top;
        let file = self.files.get(&id)?;
        let row = (offset / self.row_height) as usize;
        let line = Some(row)
            .filter(|row| *row < file.rows())
            .and_then(|row| file.old_line_at(row));
        let above = line.map_or(0, |line| file.row_of_old(line).0);
        Some(Anchor {
            file: id,
            line,
            offset: offset - above as f64 * self.row_height,
        })
    }

    /// Scrolls so that `anchor` is at the top again. When its file is gone,
    /// the one that followed it takes its place.
    fn hold(&self, anchor: &Anchor, before: &[String]) {
        let place = |id: &String| self.order.iter().position(|other| other == id);
        if let Some(index) = place(&anchor.file) {
            let header = self.sections[index].top;
            let file = &self.files[&anchor.file];
            let inside = anchor.line.is_some() || anchor.offset > header_height() + gap();
            // The header of a file that was just collapsed takes the place of
            // its rows.
            if file.rows() == 0 && inside {
                self.scroll.set_top(header);
                return;
            }
            let row = (anchor.line).map_or(0, |line| file.row_of_old(line).0);
            let above = row as f64 * self.row_height;
            self.scroll.set_top(header + above + anchor.offset);
        } else if let Some(next) = (before.iter())
            .skip_while(|id| **id != anchor.file)
            .find_map(place)
        {
            self.scroll.set_top(self.sections[next].top);
        }
    }

    /// The place of `rows` of the file at `index`.
    fn rows_at(&self, index: usize, rows: Range<usize>) -> Range<f64> {
        let top = self.sections[index].rows_top();
        top + rows.start as f64 * self.row_height..top + rows.end as f64 * self.row_height
    }
}

/// The document that commands act on.
fn shell_active(platform: &Platform) -> Option<DocumentId> {
    (platform.shell().active_document()).map(|document| document.id)
}

impl Workbench {
    pub(super) fn render_review(
        &mut self,
        view: DocumentView,
        model: Rc<ReviewModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = (view.place.group, view.document);
        let mut review = (self.reviews.remove(&key))
            .unwrap_or_else(|| ReviewView::new(view.document, window, cx));
        let element = self.draw_review(&view, &model, &mut review, window, cx);
        self.reviews.insert(key, review);
        element
    }

    fn draw_review(
        &mut self,
        view: &DocumentView,
        model: &ReviewModel,
        review: &mut ReviewView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let documents = self.review_documents(view, model);
        let style = (documents.iter())
            .find_map(|document| Some(document.open()?.1.style.clone()))
            .unwrap_or_else(|| model.style.clone());
        let row_height = row_height(style.font_size) as f32;
        let mut drawn = Drawn {
            key: (view.place.group, view.document),
            prefix: format!("{}.review", view.prefix),
            model,
            documents,
            row_height: gpui::px(row_height),
            width: (review.scroll.width() - scaled(SCROLLBAR)).max(0.),
            strip: scaled(STRIP),
            tried: 0.,
            moved: 0.,
        };
        let active = self.active_review_file(&drawn);
        self.follow_editors(&drawn, active, review, window, cx);
        self.place_files(&drawn, active, review, cx);
        if review
            .files
            .values()
            .any(|file| !file.stands_for.is_empty())
        {
            drawn.strip += scaled(REPEATS);
        }
        if (review.files.values()).any(|file| file.tried.iter().any(Option::is_some)) {
            drawn.tried = scaled(TRIED);
            drawn.strip += drawn.tried;
        }
        if (review.files.values()).any(|file| file.moved_now != MovedCode::default()) {
            drawn.moved = match review.sides() {
                Sides::Split => scaled(2. * MOVED),
                Sides::Unified => scaled(MOVED),
            };
            drawn.strip += drawn.moved;
        }
        self.pursue_goal(&drawn, review, window, cx);
        let active = self.active_review_file(&drawn);
        self.enter_review(&drawn, active, review, window, cx);
        let wanted = wanted_files(&drawn, review);
        if !wanted.is_empty() {
            let (owner, target) = (cx.weak_entity(), ViewTarget::Document(view.document));
            window.defer(cx, move |window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    let event = ReviewEvent::Open(wanted).into();
                    this.view_event(&target, event, window, cx);
                });
            });
        }

        let toolbar = self.review_toolbar(&drawn, review, cx);
        let merge = self.merge_bar(&drawn, review, cx);
        let bar = active
            .and_then(|index| drawn.documents[index].open())
            .and_then(|(view, _)| self.source_bar(view, window, cx));
        let files = self.draw_files(&drawn, active, review, &style, window, cx);
        let escape =
            (active.and_then(|index| drawn.documents[index].open())).map(|(view, _)| view.document);
        let focus = review.focus.clone();
        div()
            .flex()
            .flex_col()
            .size_full()
            .track_focus(&review.focus)
            // A click beside the texts leaves the keyboard in the text that
            // has it.
            .on_any_mouse_down({
                let focus = review.focus.clone();
                move |_, window, cx| {
                    if focus.contains_focused(window, cx) {
                        window.prevent_default();
                    }
                }
            })
            .when_some(escape, |div, id| {
                div.on_action(cx.listener(Self::on_escape(Searched::Document(id))))
            })
            .on_key_down(cx.listener({
                let (scroll, focus) = (review.scroll.clone(), review.focus.clone());
                move |_, event: &KeyDownEvent, window, cx| {
                    if focus.is_focused(window) && scroll.key(&event.keystroke, row_height) {
                        cx.stop_propagation();
                        cx.notify();
                    }
                }
            }))
            .child(toolbar)
            .children(merge)
            .children(bar)
            .child(files)
            .child(
                Probe::new(drawn.prefix.clone(), Role::Dock, "Review")
                    .value(format!("{} files", model.files.len()))
                    .focused(focus.contains_focused(window, cx))
                    .element(&self.frame),
            )
            .into_any_element()
    }

    /// Scrolls the review so that its files stay where they are on the screen while the
    /// bar above them grows by `taller`.
    pub(super) fn keep_review_in_place(&self, review: ReviewKey, taller: Pixels) {
        if let Some(review) = self.reviews.get(&review) {
            let scroll = &review.scroll;
            scroll.set_top(scroll.top() + f64::from(taller));
        }
    }

    /// Whether the review in front has the keyboard, in one of its files or
    /// beside them.
    pub(super) fn review_focused(&self, window: &Window, cx: &App) -> bool {
        let shell = self.platform.shell();
        let group = shell.editor_groups().focused().id();
        shell
            .front_document()
            .and_then(|document| self.reviews.get(&(group, document.id)))
            .is_some_and(|review| review.focus.contains_focused(window, cx))
    }

    /// The path of the active document in the review in front.
    pub(super) fn active_review_path(&self) -> Option<String> {
        let shell = self.platform.shell();
        let active = shell.active_document()?.id;
        let key = (
            shell.editor_groups().focused().id(),
            shell.front_document()?.id,
        );
        (self.reviews.get(&key)?.files.values())
            .find(|file| file.document == Some(active))
            .and_then(|file| Some(file.file()?.path.clone()))
    }

    /// Gives the keyboard to the file the user worked in last when they come
    /// back to the review by its tab.
    fn enter_review(
        &mut self,
        drawn: &Drawn,
        active: Option<usize>,
        review: &ReviewView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.entered != Some(drawn.key.1) {
            return;
        }
        self.entered = None;
        // The click left the keyboard with the window.
        if !self.focus.is_focused(window) {
            return;
        }
        let editor = active
            .and_then(|index| drawn.documents[index].open())
            .and_then(|(view, _)| self.source_editors.get(&view.document));
        match editor {
            Some(editor) => {
                (editor.input.clone()).update(cx, |input, cx| input.focus(window, cx));
            }
            None => review.focus.focus(window, cx),
        }
    }

    /// The documents of the files of `model`, in their order.
    fn review_documents(&self, view: &DocumentView, model: &ReviewModel) -> Vec<Working> {
        let shell = self.platform.shell();
        let held: HashMap<_, _> = (shell.held_documents(view.document))
            .filter_map(|document| Some((document.backing_file()?, document)))
            .collect();
        (model.files.iter())
            .map(|file| {
                // A deleted file has only its old text here, whatever its document has.
                let document = held.get(file.file.as_path());
                let Some(document) = document.filter(|_| file.working.is_some()) else {
                    return Working::Waiting;
                };
                match document.provider.loaded() {
                    None => Working::Waiting,
                    Some(Err(reason)) => Working::Failed(reason),
                    Some(Ok(())) => match self.platform.document_content(document.id) {
                        Some(ViewContent::Source(source)) => Working::Open(Box::new((
                            DocumentView {
                                place: Place {
                                    group: view.place.group,
                                    review: Some(view.document),
                                },
                                document: document.id,
                                prefix: format!("{}.review.{}", view.prefix, file.path).into(),
                            },
                            source,
                        ))),
                        _ => Working::Waiting,
                    },
                }
            })
            .collect()
    }

    /// The file that the user works in.
    fn active_review_file(&self, drawn: &Drawn) -> Option<usize> {
        let shell = self.platform.shell();
        let active = shell_active(&self.platform)?;
        if shell.editor_groups().focused().id() != drawn.key.0 {
            return None;
        }
        (drawn.documents.iter())
            .position(|document| (document.open()).is_some_and(|(view, _)| view.document == active))
    }

    /// The editor that shows a document in `view`.
    fn editor_at(&mut self, view: &DocumentView) -> Option<&mut sources::SourceEditor> {
        [&mut self.source_editors, &mut self.mirrors]
            .into_iter()
            .filter_map(|editors| editors.get_mut(&view.document))
            .find(|editor| editor.place == view.place)
    }

    /// Takes over what the editors did by themselves since the last frame:
    /// scrolling for a selection that is dragged, sideways scrolling, and
    /// showing hidden lines for a jump.
    fn follow_editors(
        &mut self,
        drawn: &Drawn,
        active: Option<usize>,
        review: &mut ReviewView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A command may have asked the active document to go somewhere.
        if let Some((view, source)) = active.and_then(|index| drawn.documents[index].open()) {
            self.sync_source(view, source, window, cx);
        }
        let mut drift = 0.;
        for (file, document) in drawn.model.files.iter().zip(&drawn.documents) {
            let Some(state) = review.files.get_mut(&file.id) else {
                continue;
            };
            if let Some(old) = &state.old {
                drift += old.dressing.drift(cx);
                if let Some(x) = old.dressing.moved_sideways(cx) {
                    state.sideways = x;
                }
                for lines in old.dressing.opened(cx) {
                    state.show_pane_lines(lines);
                }
            }
            let editor = (document.open()).and_then(|(view, _)| self.editor_at(view));
            if let Some(dressing) = editor.and_then(|editor| editor.dressing.as_ref()) {
                drift += dressing.drift(cx);
                if let Some(x) = dressing.moved_sideways(cx) {
                    state.sideways = x;
                }
                for lines in dressing.opened(cx) {
                    state.show_lines(lines);
                }
            }
        }
        if drift != 0. {
            review.scroll.set_top(review.scroll.top() + drift);
        }
    }

    /// Finds the changes and the places of all files, and keeps the top of the
    /// window and then the caret in view. A file opens when the user asked for
    /// one of its lines.
    fn place_files(
        &mut self,
        drawn: &Drawn,
        active: Option<usize>,
        review: &mut ReviewView,
        cx: &mut Context<Self>,
    ) {
        let model = drawn.model;
        let commit = (model.bases.get(model.base))
            .filter(|_| model.base_kind == BaseKind::Commit)
            .map(|commit| commit.id.clone());
        if review.commit != commit {
            review.commit = commit;
            // The user reads another commit from its start. A review that was
            // just opened still has to go to the place it was opened for.
            if !review.order.is_empty() {
                review.files.clear();
                review.searched.clear();
                (review.spot, review.goal) = (None, None);
                review.scroll.set_top(0.);
            }
        }
        if let Some(place) = &model.reveal
            && review.revealed != Some(place.number)
        {
            review.revealed = Some(place.number);
            review.goal = Some(Goal::new(place.file.clone(), place.line));
        }
        let anchor = review.anchor();
        review.sides = self.chosen_sides();
        let sides = review.sides();
        let mut regroup = false;
        for (file, document) in model.files.iter().zip(&drawn.documents) {
            let unchanged = review.unchanged;
            let state = (review.files)
                .entry(file.id.clone())
                .or_insert_with(|| FileView::new(unchanged));
            state.set_document(document.open().map(|(view, _)| view.document));
            regroup |= state.update(file, document.session(), sides, model.boxes);
            // Nobody sees a line of a collapsed file.
            state.collapsed &= !(review.goal.as_ref())
                .is_some_and(|goal| goal.file == file.id && goal.line.is_some() && !goal.shown);
        }
        let before = std::mem::take(&mut review.order);
        review.order = model.files.iter().map(|file| file.id.clone()).collect();
        review.files.retain(|id, _| review.order.contains(id));
        review.find_moved(model);
        regroup |= review.order != before;
        if regroup {
            review.find_repeats();
        }
        for file in review.files.values_mut() {
            regroup |= file.lay_out();
        }
        // The caret shows the lines around it when it goes to hidden ones.
        let caret = active.and_then(|index| {
            let (view, _) = drawn.documents[index].open()?;
            let state = self.source_editors.get(&view.document)?.input.read(cx);
            let line = state.cursor_position().line as usize;
            let caret = (view.document, state.selected_range(), state.cursor());
            Some((index, line, caret))
        });
        let mut moved = None;
        if let Some((index, line, caret)) = caret
            && review.caret.as_ref() != Some(&caret)
        {
            let file = &model.files[index];
            // Another caret of the user ends the way to a file that is not open yet.
            if review.goal.as_ref().is_some_and(|goal| goal.shown) {
                review.goal = None;
            }
            // A file that a jump just opened has its caret at the start until
            // the place is known.
            let entered = (review.caret.as_ref()).is_none_or(|(document, ..)| *document != caret.0);
            let known = !(entered && caret.2 == 0);
            review.caret = Some(caret);
            review.spot = Some(Spot {
                file: file.id.clone(),
                line,
                old: None,
            });
            if let Some(state) = review.files.get_mut(&file.id) {
                state.collapsed = false;
                if known {
                    state.show_line(line);
                }
                regroup |= state.lay_out();
            }
            moved = Some((index, line, entered));
        }

        if regroup {
            review.count_repeats();
        }
        review.leave_gone_file(&before);
        review.row_height = f64::from(f32::from(drawn.row_height));
        let (sections, height) = stack(
            (review.order.iter()).map(|id| review.files[id].rows() as f64 * review.row_height),
        );
        review.sections = sections;
        review.scroll.set_content(height);
        if let Some(anchor) = anchor {
            review.hold(&anchor, &before);
        }
        if let Some((index, line, entered)) = moved {
            let row = review.files[&review.order[index]].layout.row_of_new(line).0;
            let rows = review.rows_at(index, row..row + 1);
            if entered || review.scroll.is_far_from(&rows) {
                review.scroll.bring(rows);
            } else {
                // The text stays under the pointer while a button is held.
                let margin = if self.document_pressed {
                    0.
                } else {
                    CARET_MARGIN * review.row_height
                };
                let file = review.sections[index].top;
                review.scroll.show(rows, margin, file);
            }
        }
    }

    /// Goes to the place the user asked for: scrolls there at once, and puts
    /// the caret there when the file is open.
    fn pursue_goal(
        &mut self,
        drawn: &Drawn,
        review: &mut ReviewView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A review starts at the first change, or at the first file to decide.
        if review.spot.is_none() && review.goal.is_none() {
            let first = (drawn.model.files.iter())
                .find(|file| {
                    file.change == FileChange::Conflicted
                        || !review.files[&file.id].layout.changes.is_empty()
                })
                .or(drawn.model.files.first());
            review.goal = first.map(|file| Goal::new(file.id.clone(), None));
        }
        let Some(mut goal) = review.goal.take() else {
            if review.order.is_empty() {
                self.work_on(drawn.key.1, None, window, cx);
            }
            return;
        };
        let Some(index) = review.order.iter().position(|id| *id == goal.file) else {
            // A review that was just opened does not know its files yet.
            if review.order.is_empty() {
                review.goal = Some(goal);
            }
            return;
        };
        if review.scroll.height() == 0. {
            review.goal = Some(goal);
            return;
        }
        let file = &review.files[&goal.file];
        let first = file.first_change();
        // A file without changes only shows its header.
        let nowhere = goal.line.is_none() && first.is_none();
        let line = (goal.line).unwrap_or_else(|| first.map_or(0, |change| change.new.start));
        if !goal.shown {
            goal.shown = true;
            let half = review.scroll.height() / review.row_height / 2.;
            let rows = match goal.old {
                Some(old) => {
                    let row = file.row_of_old(old).0;
                    row..row + 1
                }
                None => file.rows_of_line(line, half as usize),
            };
            let rows = review.rows_at(index, rows);
            review.spot = Some(Spot {
                file: goal.file.clone(),
                line,
                old: goal.old,
            });
            let header = review.sections[index].top;
            if goal.line.is_none() && rows.start <= header + review.scroll.height() / 2. {
                review.scroll.set_top(header);
            } else {
                review.scroll.bring(rows);
            }
        }
        let shell = self.platform.shell();
        let in_front = shell.editor_groups().focused().id() == drawn.key.0;
        // The user may have given the keyboard to something else meanwhile.
        let free = in_front
            && (self.focus.is_focused(window) || review.focus.contains_focused(window, cx));
        let reached = match (&drawn.documents[index], file.panes) {
            (Working::Open(open), _) if !nowhere => {
                let (view, source) = &**open;
                self.sync_source(view, source, window, cx);
                let Some(input) = (self.source_editors.get(&view.document))
                    .filter(|editor| editor.place == view.place)
                    .map(|editor| editor.input.clone())
                else {
                    return;
                };
                input.update(cx, |state, cx| {
                    let line = line.min(state.text().lines_len().saturating_sub(1));
                    let text = state.text().slice_line(line).to_string();
                    let indent = text.chars().take_while(|c| c.is_whitespace()).count();
                    let column = if text.trim().is_empty() { 0 } else { indent };
                    let position = Position::new(line as u32, column as u32);
                    state.unfold_at(position, cx);
                    place_caret(state, position, free, window, cx);
                });
                let state = input.read(cx);
                review.caret = Some((view.document, state.selected_range(), state.cursor()));
                // The review shows the place already. An old line can be out of
                // sight of the caret, which the editor must not scroll to then.
                let editor = self.source_editors.get_mut(&view.document);
                if let Some(dressing) = editor.and_then(|editor| editor.dressing.as_mut()) {
                    dressing.park();
                }
                Some(view.document)
            }
            (Working::Waiting, Panes::Both | Panes::Working) if !nowhere => {
                review.goal = Some(goal);
                None
            }
            _ => None,
        };
        // What is typed before the file is open must not go to the last one.
        if reached.is_none() && free {
            review.focus.focus(window, cx);
        }
        self.work_on(drawn.key.1, reached, window, cx);
    }

    /// Lets commands act on `file`, a part of the review `host`, or on the
    /// review itself.
    fn work_on(
        &mut self,
        host: DocumentId,
        file: Option<DocumentId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = shell_active(&self.platform);
        (self.platform.shell_mut()).focus_held_document(host, file);
        if shell_active(&self.platform) != before {
            let owner = cx.weak_entity();
            window.defer(cx, move |window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.platform.focus_held_document(host, file);
                    this.after_change(window, cx);
                });
            });
        }
    }

    /// The files in view and the scrollbar.
    fn draw_files(
        &mut self,
        drawn: &Drawn,
        active: Option<usize>,
        review: &mut ReviewView,
        style: &SourceStyle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scale = f64::from(window.scale_factor());
        // Whole pixels keep the text sharp.
        let top = (review.scroll.top() * scale).round() / scale;
        let height = review.scroll.height();
        let at = review.spot().map(|(index, _)| index);
        let mut children = Vec::new();
        let mut settling = Vec::new();
        for (index, file) in drawn.model.files.iter().enumerate() {
            let place = in_window(&review.sections[index], top, height);
            let mut state = (review.files.remove(&file.id)).expect("every file has a view");
            let slice = place.and_then(|(_, slice)| slice);
            if slice.is_some() || active == Some(index) {
                let rows = self.draw_rows(drawn, index, &mut state, slice, style, window, cx);
                children.push(rows);
                let editor = (drawn.documents[index].open())
                    .and_then(|(view, _)| self.editor_at(view))
                    .and_then(|editor| editor.dressing.as_ref());
                settling.extend(editor.map(Dressing::settling));
                settling.extend(state.old.as_ref().map(|old| old.dressing.settling()));
            }
            if let Some((header, _)) = place {
                // A deleted file is never the active document.
                let active = active.or(at) == Some(index);
                let header = self
                    .review_header(drawn, index, &state, active, cx)
                    .absolute()
                    .top(gpui::px(header as f32))
                    .left_0()
                    .w(gpui::px(drawn.width))
                    .h(gpui::px(header_height() as f32));
                children.push(header.into_any_element());
            }
            review.files.insert(file.id.clone(), state);
        }
        let hint = drawn
            .model
            .files
            .is_empty()
            .then(|| self.hint(&drawn.prefix, &drawn.model.empty_hint));
        let owner = cx.entity_id();
        let scroll = review.scroll.clone();
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .on_prepaint(move |bounds, window, cx| {
                if scroll.set_view(bounds) {
                    window.defer(cx, move |_, cx| cx.notify(owner));
                }
            })
            .child(self.wheel(review, drawn.row_height, cx))
            .children(children)
            .children(hint)
            .child(self.review_marks(drawn, review, cx))
            .child(
                canvas(
                    |_, _, _| {},
                    move |_, (), window, cx| {
                        let moved = (settling.iter()).fold(false, |moved, editor| {
                            // Every editor has to be noted.
                            editor.note(cx) | moved
                        });
                        if moved {
                            window.defer(cx, move |_, cx| cx.notify(owner));
                        }
                    },
                )
                .absolute()
                .size_0(),
            )
            .into_any_element()
    }

    /// Takes the wheel before the editors do, which would scroll only
    /// themselves. Scrolling that is mostly sideways stays with them.
    fn wheel(
        &self,
        review: &ReviewView,
        row_height: Pixels,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let scroll = review.scroll.clone();
        let owner = cx.entity_id();
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                        return;
                    }
                    let delta = event.delta.pixel_delta(row_height);
                    if event.modifiers.shift || delta.x.abs() > delta.y.abs() {
                        return;
                    }
                    let rows = match event.delta {
                        // One step of a wheel moves by a few whole rows.
                        ScrollDelta::Lines(lines) => lines.y * f32::from(row_height),
                        ScrollDelta::Pixels(_) => f32::from(delta.y),
                    };
                    let before = scroll.top();
                    scroll.set_top(before - f64::from(rows));
                    if scroll.top() != before {
                        cx.notify(owner);
                    }
                    cx.stop_propagation();
                });
            },
        )
        .absolute()
        .inset_0()
    }

    /// The rows of the file at `index` that are in `slice`, with the controls
    /// of their changes. Without a slice only the working editor is laid out,
    /// where it cannot be seen, because the keyboard is in it.
    #[allow(clippy::too_many_arguments)]
    fn draw_rows(
        &mut self,
        drawn: &Drawn,
        index: usize,
        state: &mut FileView,
        slice: Option<Slice>,
        style: &SourceStyle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let file = &drawn.model.files[index];
        let row_height = drawn.row_height;
        let area = Panels::new(state.panes, drawn.width, drawn.strip);
        let (top, height) = match slice {
            Some(slice) => (slice.top as f32, slice.height as f32),
            None => (PARKED, 8. * f32::from(row_height)),
        };
        let body = div()
            .absolute()
            .top(gpui::px(top))
            .left_0()
            .w(gpui::px(drawn.width))
            .h(gpui::px(height))
            .bg(source_surface())
            .overflow_hidden();
        if state.panes == Panes::Message {
            let text = (file.problem.clone()).unwrap_or_else(|| "The file is gone".to_owned());
            return body
                .child(self.hint(&format!("{}.{}", drawn.prefix, file.path), &text))
                .into_any_element();
        }
        if let Working::Failed(reason) = &drawn.documents[index] {
            return body
                .child(self.hint(&format!("{}.{}", drawn.prefix, file.path), reason))
                .into_any_element();
        }
        let (old_look, new_look) = state.looks(&Colors::of(cx));
        let painted = (state.panes == Panes::Working).then(|| old_look.clone());
        let skipped = |side: &retrowork_platform::changes::SideLayout| {
            side.skipped as f64 * f64::from(f32::from(row_height))
        };
        let above = slice.map_or(0., |slice| slice.above);

        let mut children = Vec::new();
        if let (Some(left), Some(_)) = (area.old.clone(), slice) {
            let base = state.base.clone();
            let languages = self.platform.services().get::<SourceLanguages>();
            let path = file.old_path.as_deref().unwrap_or(&file.path);
            let language =
                languages.and_then(|languages| languages.for_file(Path::new(path), &base));
            let are_numbered = state.undecided.is_empty();
            let old = (state.old).get_or_insert_with(|| OldText::new(window, cx));
            old.show(
                &base,
                (language.map(|language| language.name), are_numbered),
                style,
                window,
                cx,
            );
            let down = above + skipped(&old_look.side);
            old.dressing.wear(old_look, cx);
            old.dressing
                .place(state.sideways, down, gpui::px(height), cx);
            let input = old.input.clone();
            children.push(
                div()
                    .absolute()
                    .left(gpui::px(left.start))
                    .w(gpui::px(left.end - left.start))
                    .h_full()
                    .child(old.dressing.keep())
                    .child(
                        Editor::new(&input)
                            .xsmall()
                            .line_height(row_height)
                            .when(!style.font_family.is_empty(), |editor| {
                                editor.font_family(style.font_family.clone())
                            })
                            .text_size(text_size(style.font_size))
                            .context_menu(|empty, _, _| empty)
                            .readonly(true)
                            .appearance(false)
                            .bordered(false)
                            .h(gpui::relative(1.)),
                    )
                    .child(
                        Probe::new(
                            format!("{}.{}.old", drawn.prefix, file.path),
                            Role::TextField,
                            "Old text",
                        )
                        .focused(input.read(cx).focus_handle(cx).is_focused(window))
                        .element(&self.frame),
                    )
                    .into_any_element(),
            );
        }
        if let (Some(right), Some((view, source))) =
            (area.new.clone(), drawn.documents[index].open())
        {
            let mut synced = self.sync_source(view, source, window, cx);
            let down = above + skipped(&new_look.side);
            let sideways = state.sideways;
            let mut kept = None;
            if let Some(editor) = self.editor_at(view) {
                let mut dressing = (editor.dressing.take())
                    .unwrap_or_else(|| Dressing::new(&editor.input, window, cx));
                dressing.wear(new_look, cx);
                if slice.is_some() {
                    dressing.place(sideways, down, gpui::px(height), cx);
                } else {
                    dressing.park();
                }
                kept = Some(dressing.keep());
                editor.dressing = Some(dressing);
            }
            let input = synced.input.clone();
            let area = self.source_area(view, source, &mut synced, Some(row_height), window, cx);
            children.push(
                div()
                    .absolute()
                    .left(gpui::px(right.start))
                    .w(gpui::px(right.end - right.start))
                    .h_full()
                    .children(kept)
                    .child(area)
                    .children(painted.filter(|_| slice.is_some()).and_then(|look| {
                        self.painted_old_lines(
                            file, state, look, input, above, height, style, row_height,
                        )
                    }))
                    .into_any_element(),
            );
        }
        if let Some(slice) = slice {
            children.push(self.review_strip(drawn, index, state, area.strip, slice, cx));
            children.extend(self.hidden_rows(drawn, index, state, slice, cx));
            children.extend(self.conflict_rows(drawn, index, state, &area, slice, cx));
        }
        body.children(children).into_any_element()
    }

    /// The old lines of the changes in view, which are to look like `look`, for
    /// the blank rows that the working editor has for them.
    #[allow(clippy::too_many_arguments)]
    fn painted_old_lines(
        &self,
        file: &ReviewFile,
        state: &mut FileView,
        look: Look,
        input: Entity<gpui::component::input::EditorState>,
        above: f64,
        height: f32,
        style: &SourceStyle,
        row_height: Pixels,
    ) -> Option<AnyElement> {
        let base = &state.base;
        let rows = f64::from(f32::from(row_height));
        let lines = state.old_rows_within(above, f64::from(height), rows);
        if lines.is_empty() {
            return None;
        }
        if (state.painted.as_ref()).is_none_or(|painted| !Arc::ptr_eq(&painted.text, base)) {
            let languages = self.platform.services().get::<SourceLanguages>();
            let path = file.old_path.as_deref().unwrap_or(&file.path);
            let language =
                languages.and_then(|languages| languages.for_file(Path::new(path), base));
            let source = OldSource::new(base, language.map(|language| language.name));
            state.painted = Some(Rc::new(source));
        }
        let source = state.painted.clone()?;
        let are_numbered = state.undecided.is_empty();
        let painted = old_lines(source, lines, look, are_numbered, row_height, style, input);
        Some(painted.into_any_element())
    }
}

/// Where the texts of a file and the strip of its controls are, from left to
/// right.
struct Panels {
    old: Option<Range<f32>>,
    /// Where the strip starts.
    strip: f32,
    new: Option<Range<f32>>,
}

impl Panels {
    /// Shares `width` among the texts and the `strip`, which is that wide.
    fn new(panes: Panes, width: f32, strip: f32) -> Self {
        match panes {
            Panes::Both => {
                let half = ((width - strip) / 2.).floor().max(0.);
                Self {
                    old: Some(0. ..half),
                    strip: half,
                    new: Some(half + strip..width.max(half + strip)),
                }
            }
            _ => {
                let text = Some(strip..width.max(strip));
                let old = panes == Panes::Old;
                Self {
                    old: text.clone().filter(|_| old),
                    strip: 0.,
                    new: text.filter(|_| !old),
                }
            }
        }
    }
}

/// The colours of the changes on one side.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SideColors {
    /// Behind a changed line.
    line: gpui::Hsla,
    /// Behind a changed word.
    word: gpui::Hsla,
    /// Behind a changed line whose code is in another place, too.
    moved: gpui::Hsla,
    /// Behind the marker of a side of a conflict.
    marker: gpui::Hsla,
}

/// The colours of a review.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Colors {
    removed: SideColors,
    added: SideColors,
    /// Those of the two sides of a conflict.
    conflict: [SideColors; 2],
    /// Behind the blank rows of a change, and behind what both sides of a
    /// conflict started from.
    blank: gpui::Hsla,
}

impl Colors {
    /// The colours of the theme. Lines that moved have others, as Git shows them,
    /// too.
    fn of(cx: &App) -> Self {
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let word = if is_dark { 0.42 } else { 0.36 };
        let [removed, added, went, came] = if is_own_theme(theme) {
            let (removed, added) = if is_dark {
                (0xf85149, 0x2ea043)
            } else {
                (0xff6b62, 0x2da44e)
            };
            [removed, added, 0xa371f7, 0x2f9fd0].map(|color| gpui::Hsla::from(gpui::rgb(color)))
        } else {
            // Those of some themes are nearly grey, and their red looks like green.
            [theme.red, theme.green, theme.magenta, theme.cyan].map(|color| gpui::Hsla {
                s: color.s.max(LIVELY),
                ..color
            })
        };
        let [ours, theirs] = [Tone::Info, Tone::Warning].map(|tone| signal(tone, cx));
        let side = |color: gpui::Hsla, moved: gpui::Hsla| SideColors {
            line: color.opacity(0.16),
            word: color.opacity(word),
            moved: moved.opacity(0.16),
            marker: color.opacity(0.28),
        };
        Self {
            removed: side(removed, went),
            added: side(added, came),
            conflict: [side(ours, ours), side(theirs, theirs)],
            blank: gpui::Hsla::from(text_muted()).opacity(0.10),
        }
    }
}

/// The files that are in view, or nearly, and whose documents are still to be
/// opened. Each is asked for once.
fn wanted_files(drawn: &Drawn, review: &mut ReviewView) -> Vec<String> {
    let height = review.scroll.height();
    let near = review.scroll.top() - height..review.scroll.top() + 2. * height;
    let mut wanted = Vec::new();
    for (index, file) in drawn.model.files.iter().enumerate() {
        let section = &review.sections[index];
        let state = review
            .files
            .get_mut(&file.id)
            .expect("every file has a view");
        if height > 0.
            && !state.asked
            && !state.collapsed
            && matches!(state.panes, Panes::Both | Panes::Working)
            && section.top < near.end
            && section.rows_end() > near.start
        {
            state.asked = true;
            wanted.push(file.id.clone());
        }
    }
    wanted
}
