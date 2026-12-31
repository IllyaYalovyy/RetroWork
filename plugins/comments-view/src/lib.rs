//! Draws the Comments pane: a card for each comment, and text fields to write
//! in.
//!
//! It is apart from the module that keeps the comments, which does not depend
//! on a user interface.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

use std::{cell::RefCell, collections::HashMap, rc::Rc, sync::Arc};

use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClickEvent, Div, Entity, Focusable as _, Hsla,
    InteractiveElement as _, IntoElement, KeyBinding, ListAlignment, ListOffset, ListState,
    ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, ElementExt as _, Selectable as _, Sizable as _, Size,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        input::{Enter, Escape, InputEvent, Textarea, TextareaState},
        scroll::ScrollableElement as _,
        spinner::Spinner,
        text::TextView,
    },
    div, list,
};
use retrowork_comments::{
    ThreadId,
    pane::{
        Asked, Card, Code, Draft, FileCards, PaneEvent, PaneModel, Reviewed, Said, Scope, lines,
    },
};
use retrowork_platform::{
    ActivationContext, ActivationError, Dependency, Module, ModuleGuard, ModuleManifest,
};
use retrowork_workbench::{
    px,
    semantics::{Control, Role},
    views::{EventSink, Observer, ViewContext, ViewRenderer, ViewRenderers, formatted},
};
use semver::Version;

/// Module id.
pub const MODULE_ID: &str = "retrowork.comments-view";

const SCOPE_FILE: &str = "scope.file";
const SCOPE_ALL: &str = "scope.all";
const RESOLVED: &str = "resolved";
const ADD: &str = "add";
const REVIEW: &str = "review";
const REPORT: &str = "report";

/// Text, and what is less important than it.
const TEXT: f32 = 13.;
const SMALL: f32 = 12.;

/// A longer text, in bytes, gets the whole width of a narrow pane.
const LONG_REPORT: usize = 80;

/// What the place of a comment gets at least, for text such as "Lines 120–135".
const PLACE_WIDTH: f32 = 90.;

/// Longer lines are hard to read.
const WIDEST_CARD: f32 = 920.;

/// How far beyond its edges the list draws cards.
const OVERDRAW: f32 = 300.;

const FIELD_HINT: &str = "Ctrl+Enter saves the comment";

/// Where the keys of the pane work.
const KEY_CONTEXT: &str = "Comments";

/// Draws the pane of the Comments module.
pub struct CommentsViewModule;

impl Module for CommentsViewModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, "Comments View", Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_comments::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(
                retrowork_workbench::views::MODULE_ID,
                "^0.1",
            ))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.require_service::<ViewRenderers>()?
            .register(cx, CommentsRenderer::default())
    }
}

/// Passes on what the user asks for.
type Ask = Arc<EventSink<PaneEvent>>;

#[derive(Default)]
struct CommentsRenderer(RefCell<Option<Drawn>>);

/// What stays from one frame to the next.
struct Drawn {
    /// What the rows were made of.
    files: Rc<[FileCards]>,
    scope: Scope,
    rows: Rc<[Row]>,
    list: ListState,
    fields: HashMap<ThreadId, Field>,
    /// The last request for the keyboard that was carried out.
    focused: u64,
    /// The comment at the caret as of the last frame.
    active: Option<ThreadId>,
    wanted: Wanted,
}

/// What has to come into view, if anything.
type Wanted = Rc<RefCell<Option<Part>>>;

#[derive(Clone, Debug, PartialEq)]
enum Part {
    Card(ThreadId),
    /// The text field in a card.
    Field(ThreadId),
}

impl Part {
    fn card(&self) -> &ThreadId {
        let (Self::Card(id) | Self::Field(id)) = self;
        id
    }
}

/// One entry of the list.
#[derive(Clone, PartialEq)]
enum Row {
    /// A file and the number of its comments.
    File(SharedString, usize),
    Card(Card),
}

impl Row {
    fn is(&self, id: &ThreadId) -> bool {
        matches!(self, Self::Card(card) if card.id == *id)
    }
}

/// A text field in which the user writes.
struct Field {
    /// Which text it was opened for.
    purpose: Option<String>,
    input: Entity<TextareaState>,
    _events: Subscription,
}

fn purpose(draft: &Draft) -> Option<String> {
    draft.rewrites.map(|written| written.to_rfc3339())
}

impl Drawn {
    fn new(cx: &mut App) -> Self {
        let ask = Enter {
            secondary: true,
            shift: true,
        };
        let field = format!("{KEY_CONTEXT} > Input");
        cx.bind_keys([KeyBinding::new("ctrl-shift-enter", ask, Some(&field))]);
        Self {
            files: Rc::default(),
            scope: Scope::default(),
            rows: Rc::default(),
            list: ListState::new(0, ListAlignment::Top, px(OVERDRAW)),
            fields: HashMap::new(),
            focused: 0,
            active: None,
            wanted: Wanted::default(),
        }
    }

    /// Takes over what the pane shows now. Cards that stay the same keep
    /// their place on the screen, unless the list is at its top. What comes
    /// above them is seen then.
    fn update(
        &mut self,
        model: &PaneModel,
        (ask, guard): (&Ask, &ModuleGuard),
        window: &mut Window,
        cx: &mut App,
    ) {
        if !Rc::ptr_eq(&self.files, &model.files) || self.scope != model.scope {
            self.files = Rc::clone(&model.files);
            self.scope = model.scope;
            self.update_fields(ask, window, cx);
            let rows = rows(&model.files, model.scope);
            let same = |a: &&Row, b: &&Row| a == b;
            let pairs = || self.rows.iter().zip(rows.iter());
            let before = pairs().take_while(|(a, b)| same(a, b)).count();
            let rest = self.rows.len().min(rows.len()) - before;
            let after = (self.rows.iter().rev().zip(rows.iter().rev()))
                .take(rest)
                .take_while(|(a, b)| same(a, b))
                .count();
            let old = before..self.rows.len() - after;
            let new = &rows[before..rows.len() - after];
            // A card stays drawn while the user writes in it, even if it is
            // scrolled out of view.
            let focus = (new.iter()).map(|row| match row {
                Row::Card(card) => {
                    (self.fields.get(&card.id)).map(|field| field.input.read(cx).focus_handle(cx))
                }
                Row::File(..) => None,
            });
            let (top, same_cards) = (self.list.logical_scroll_top(), old.len() == new.len());
            self.list.splice_focusable(old, focus.collect::<Vec<_>>());
            let is_at_top = top.item_ix == 0 && top.offset_in_item <= px(0.);
            if same_cards || is_at_top {
                self.list.scroll_to(top);
            }
            self.rows = rows;
        }
        if self.active != model.active {
            self.active.clone_from(&model.active);
            *self.wanted.borrow_mut() = model.active.clone().map(Part::Card);
        }
        if let Some((id, serial)) = &model.focus
            && *serial > self.focused
        {
            self.focused = *serial;
            if let Some(field) = self.fields.get(id) {
                *self.wanted.borrow_mut() = Some(Part::Field(id.clone()));
                let (input, guard) = (field.input.clone(), guard.clone());
                window.defer(cx, move |window, cx| {
                    let _ = guard.call(|| {
                        input.update(cx, |input, cx| input.focus(window, cx));
                    });
                });
            }
        }
    }

    /// Gives the keyboard to the field of the comment at the caret, or else to
    /// the first field, if the user is writing any.
    fn enter(&mut self, window: &mut Window, cx: &mut App) {
        let first = self.rows.iter().filter_map(|row| match row {
            Row::Card(card) => Some(&card.id),
            Row::File(..) => None,
        });
        let mut ids = self.active.iter().chain(first);
        let Some((id, field)) = ids.find_map(|id| Some((id, self.fields.get(id)?))) else {
            return;
        };
        *self.wanted.borrow_mut() = Some(Part::Field(id.clone()));
        field.input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Makes a text field for each draft, and drops the others.
    fn update_fields(&mut self, ask: &Ask, window: &mut Window, cx: &mut App) {
        let mut before = std::mem::take(&mut self.fields);
        for card in self.files.iter().flat_map(|file| &file.cards) {
            let Some(draft) = &card.draft else { continue };
            let purpose = purpose(draft);
            let field = (before.remove(&card.id))
                .filter(|field| field.purpose == purpose)
                .unwrap_or_else(|| Field::new(card, draft, &self.wanted, ask, window, cx));
            self.fields.insert(card.id.clone(), field);
        }
    }
}

fn rows(files: &[FileCards], scope: Scope) -> Rc<[Row]> {
    let mut rows = Vec::new();
    for file in files {
        if scope == Scope::All {
            rows.push(Row::File(file.path.clone().into(), file.cards.len()));
        }
        rows.extend(file.cards.iter().cloned().map(Row::Card));
    }
    rows.into()
}

impl Field {
    fn new(
        card: &Card,
        draft: &Draft,
        wanted: &Wanted,
        ask: &Ask,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 12)
                .placeholder(FIELD_HINT)
                .default_value(draft.text.clone())
        });
        let (ask, wanted, id) = (Arc::clone(ask), Rc::clone(wanted), card.id.clone());
        let events = window.subscribe(&input, cx, move |input, event, window, cx| {
            ask.send_from(window, cx, |cx| {
                let text = || input.read(cx).value().to_string();
                Some(match event {
                    InputEvent::Change => {
                        // The field may need more room now.
                        *wanted.borrow_mut() = Some(Part::Field(id.clone()));
                        PaneEvent::Typed(id.clone(), text())
                    }
                    InputEvent::PressEnter {
                        secondary: true,
                        shift: true,
                    } => PaneEvent::SubmitAndAsk(id.clone(), text()),
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => PaneEvent::Submit(id.clone(), text()),
                    _ => return None,
                })
            });
        });
        Self {
            purpose: purpose(draft),
            input,
            _events: events,
        }
    }
}

impl ViewRenderer for CommentsRenderer {
    type Model = PaneModel;

    fn controls(&self) -> &'static [&'static str] {
        &[SCOPE_FILE, SCOPE_ALL, RESOLVED, ADD]
    }

    fn render(&self, model: &PaneModel, context: &mut ViewContext<'_, PaneEvent>) -> AnyElement {
        let (ask, guard) = (Arc::new(context.sink("cards")), context.guard());
        let mut drawn = self.0.borrow_mut();
        let drawn = drawn.get_or_insert_with(|| Drawn::new(context.app));
        drawn.update(model, (&ask, &guard), context.window, context.app);
        if context.take_keyboard() {
            drawn.enter(context.window, context.app);
        }
        let observer = context.observer();
        let cards = Cards {
            rows: Rc::clone(&drawn.rows),
            fields: (drawn.fields.iter())
                .map(|(id, field)| (id.clone(), field.input.clone()))
                .collect(),
            wanted: Rc::clone(&drawn.wanted),
            active: model.active.clone(),
            target: model.target.clone(),
            assistant: model.assistant.clone(),
            observer: observer.clone(),
            ask,
            guard: guard.clone(),
        };
        let theme = context.app.theme();
        let (muted, warning) = (theme.muted_foreground, theme.warning);
        let bar = cards.bar(model);
        let review = (model.review.as_ref()).map(|asked| {
            let events = (PaneEvent::ReviewAgain, PaneEvent::StopReview);
            let id = match asked {
                Asked::Done { .. } => REPORT,
                Asked::Working(_) | Asked::Failed(_) => REVIEW,
            };
            (div().px_2()).child(cards.asked(id, asked, events, context.app))
        });
        let problems = (model.problems.iter().enumerate()).map(|(index, problem)| {
            div()
                .relative()
                .px_2()
                .text_size(px(SMALL))
                .text_color(warning)
                .child(problem.clone())
                .child(observer.observe(Control::new(
                    format!("problem.{index}"),
                    Role::Text,
                    problem.clone(),
                )))
        });
        let notice = (model.notice.iter()).map(|notice| {
            div()
                .relative()
                .px_2()
                .text_size(px(SMALL))
                .text_color(muted)
                .child(notice.clone())
                .child(observer.observe(Control::new("notice", Role::Text, notice.clone())))
        });
        let content = if cards.rows.is_empty() {
            div()
                .relative()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .text_center()
                .text_color(muted)
                .child(model.hint.clone())
                .child(observer.observe(Control::new("empty", Role::Text, model.hint.clone())))
        } else {
            let state = drawn.list.clone();
            let go = approach(&drawn.wanted, &drawn.rows, &state, guard);
            div()
                .relative()
                .size_full()
                .child(
                    list(state.clone(), move |row, window, cx| {
                        let drawn = cards.guard.call(|| cards.row(row, window, cx));
                        drawn.unwrap_or_else(|_| gpui::Empty.into_any_element())
                    })
                    .size_full(),
                )
                .on_prepaint(go)
                .vertical_scrollbar(&state)
        };
        div()
            .key_context(KEY_CONTEXT)
            .size_full()
            .flex()
            .flex_col()
            .text_size(px(TEXT))
            .child(bar)
            .children(review)
            .children(notice)
            .children(problems)
            .child(div().flex_1().min_h_0().child(content))
            .into_any_element()
    }
}

/// Scrolls to the card that has to come into view if the list has just been
/// laid out without it. In the next frame it is there and does the rest.
fn approach(
    wanted: &Wanted,
    rows: &Rc<[Row]>,
    list: &ListState,
    guard: ModuleGuard,
) -> impl Fn(Bounds<Pixels>, &mut Window, &mut App) + 'static {
    let (wanted, rows, list) = (Rc::clone(wanted), Rc::clone(rows), list.clone());
    move |view, window, cx| {
        let _ = guard.call(|| {
            let mut wanted = wanted.borrow_mut();
            // Without any room no card is drawn.
            let Some(part) = wanted.as_ref().filter(|_| view.size.height > px(0.)) else {
                return;
            };
            if let Some(item_ix) = rows.iter().position(|row| row.is(part.card())) {
                list.scroll_to(ListOffset {
                    item_ix,
                    offset_in_item: px(0.),
                });
                window.defer(cx, |window, _| window.refresh());
            } else {
                *wanted = None;
            }
        });
    }
}

/// Whether what is drawn at `bounds` is on the screen from its top, and as much of it as
/// `view` has room for.
fn is_in_view(bounds: Bounds<Pixels>, view: Bounds<Pixels>) -> bool {
    let height = bounds.size.height.min(view.size.height);
    height > px(0.) && view.top() <= bounds.top() && bounds.top() + height <= view.bottom()
}

/// Has the list show what is drawn at `bounds` in it. If the list is too low
/// for all of that, it shows the beginning, or the `end`.
fn show(mut bounds: Bounds<Pixels>, end: bool, window: &mut Window) {
    let height = (bounds.size.height).min(window.content_mask().bounds.size.height);
    if end {
        bounds.origin.y += bounds.size.height - height;
    }
    bounds.size.height = height;
    window.request_autoscroll(bounds);
}

/// What the rows of the list are drawn from.
struct Cards {
    rows: Rc<[Row]>,
    fields: HashMap<ThreadId, Entity<TextareaState>>,
    wanted: Wanted,
    active: Option<ThreadId>,
    target: Result<String, String>,
    assistant: Option<Rc<str>>,
    observer: Observer,
    ask: Ask,
    guard: ModuleGuard,
}

impl Cards {
    /// The controls above the list.
    fn bar(&self, model: &PaneModel) -> Div {
        let scope = |id: &'static str, label: &'static str, scope| {
            let selected = model.scope == scope;
            let button = Button::new(id).ghost().label(label).selected(selected);
            self.observed(
                button,
                Control::new(id, Role::Tab, label).selected(selected),
                PaneEvent::Show(scope),
            )
        };
        let label = match model.hidden {
            0 => "Resolved".to_owned(),
            hidden => format!("Resolved ({hidden})"),
        };
        let ask = Arc::clone(&self.ask);
        let resolved = Checkbox::new(RESOLVED)
            .xsmall()
            .label(label.clone())
            .tooltip("List resolved comments too")
            .checked(model.show_resolved)
            .on_click(move |show, window, cx| {
                ask.send_from(window, cx, |_| Some(PaneEvent::ShowResolved(*show)));
            });
        let resolved = div()
            .relative()
            .child(resolved)
            .child(self.observer.observe(
                Control::new(RESOLVED, Role::Button, label).selected(model.show_resolved),
            ));
        let (label, reason) = match (&model.add, &model.target) {
            (Some(there), _) => (format!("Reply on {there}"), None),
            (None, Ok(target)) => (format!("Comment on {target}"), None),
            (None, Err(reason)) => ("Comment".to_owned(), Some(reason.clone())),
        };
        let add = Button::new(ADD)
            .icon(IconName::MessageSquarePlus)
            .label(label.clone())
            .tooltip(reason.clone().unwrap_or_else(|| label.clone()))
            .disabled(reason.is_some());
        let control = Control::new(ADD, Role::Button, label).disabled_reason(reason);
        let add = self.observed(add, control, PaneEvent::Add);
        let offered = (model.assistant.as_deref().zip(model.reviews))
            .filter(|_| matches!(model.review, None | Some(Asked::Done { .. })));
        let review = offered.map(|(assistant, reviewed)| {
            let label = format!("Review with {assistant}…");
            let tooltip = match reviewed {
                Reviewed::Changes => format!("{assistant} comments on the changes in front"),
                Reviewed::Code => {
                    format!("{assistant} comments on a file, a module, a folder or the project")
                }
            };
            let button = Button::new(REVIEW)
                .icon(IconName::MessageSquareDiff)
                .label(label.clone())
                .tooltip(tooltip);
            self.observed(
                button,
                Control::new(REVIEW, Role::Button, label),
                PaneEvent::Review(reviewed),
            )
        });
        div()
            .flex()
            .flex_wrap()
            .flex_none()
            .items_center()
            .gap_x_3()
            .gap_y_1()
            .px_2()
            .py_1()
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(scope(SCOPE_FILE, "This File", Scope::File))
                    .child(scope(SCOPE_ALL, "All Files", Scope::All)),
            )
            .child(resolved)
            .child(div().flex_1())
            .children(review)
            .child(add)
    }

    /// A small button that asks for `event`.
    fn observed(&self, button: Button, control: Control, event: PaneEvent) -> Div {
        let ask = Arc::clone(&self.ask);
        let button = button
            .xsmall()
            .on_click(move |_, window, cx| ask.send_from(window, cx, |_| Some(event.clone())));
        (div().relative().flex_none())
            .child(button)
            .child(self.observer.observe(control))
    }

    /// A button with only an icon.
    fn icon(&self, id: String, icon: IconName, label: String, event: PaneEvent) -> Div {
        let button = Button::new(SharedString::from(id.clone()))
            .ghost()
            .icon(icon)
            .tooltip(label.clone())
            .accessibility_label(label.clone());
        self.observed(button, Control::new(id, Role::Button, label), event)
    }

    fn row(&self, index: usize, window: &Window, cx: &App) -> AnyElement {
        match self.rows.get(index) {
            Some(Row::File(path, count)) => self.file(index, path, *count, cx).into_any_element(),
            Some(Row::Card(card)) => (div().px_2().py_1())
                .child(self.card(index, card, window, cx))
                .into_any_element(),
            None => gpui::Empty.into_any_element(),
        }
    }

    fn file(&self, index: usize, path: &SharedString, count: usize, cx: &App) -> Div {
        let muted = || div().text_color(cx.theme().muted_foreground);
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        div()
            .relative()
            .flex()
            .gap_2()
            .px_2()
            .pt_2()
            .child(div().flex_none().child(name.to_owned()))
            .child((muted().flex_1().min_w_0().truncate()).child(folder.to_owned()))
            .child(muted().flex_none().child(count.to_string()))
            .child(
                self.observer.observe(
                    Control::new(format!("row.{index}"), Role::Text, path.to_string())
                        .value(count.to_string()),
                ),
            )
    }

    fn card(&self, index: usize, card: &Card, window: &Window, cx: &App) -> Div {
        let theme = cx.theme();
        let active = self.active.as_ref() == Some(&card.id);
        let edge = if active { theme.warning } else { theme.border };
        let said = (card.entries.iter().map(|said| said.text.as_str())).collect::<Vec<_>>();
        let control = Control::new(format!("row.{index}"), Role::Row, lines(&card.rows))
            .value(said.join("\n"))
            .selected(active);
        let entries = (card.entries.iter().enumerate())
            .map(|(n, said)| self.said((index, n), card, said, window, cx));
        // The text of a new reply comes after the others.
        let reply = (card.draft.as_ref())
            .filter(|draft| draft.rewrites.is_none())
            .map(|_| {
                let label = if card.entries.is_empty() {
                    "Comment"
                } else {
                    "Reply"
                };
                self.field(index, card, label, window, cx)
            });
        let (wanted, id) = (Rc::clone(&self.wanted), card.id.clone());
        let guard = self.guard.clone();
        let unread = card
            .unread
            .then(|| (Arc::clone(&self.ask), card.id.clone()));
        div()
            .relative()
            .max_w(px(WIDEST_CARD))
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_1()
            .rounded(theme.radius)
            .border_1()
            .border_color(edge)
            .child(self.observer.observe(control))
            .child(self.header(index, card, cx))
            .children((card.state != Code::Same).then(|| code(card, cx)))
            .children(entries)
            .children((card.asked.as_ref()).map(|asked| {
                let again = PaneEvent::Ask(card.id.clone());
                let stop = PaneEvent::StopAsking(card.id.clone());
                self.asked(&format!("row.{index}.asked"), asked, (again, stop), cx)
            }))
            .children(reply)
            .on_prepaint(move |bounds, window, cx| {
                let _ = guard.call(|| {
                    let view = window.content_mask().bounds;
                    if let Some((ask, id)) = &unread
                        && is_in_view(bounds, view)
                    {
                        let (ask, id) = (Arc::clone(ask), id.clone());
                        window.defer(cx, move |window, cx| {
                            ask.send_from(window, cx, |_| Some(PaneEvent::Seen(id)));
                        });
                    }
                    // The text field had its turn. If it is still wanted, there is
                    // none.
                    let part = (wanted.borrow_mut()).take_if(|part| *part.card() == id);
                    if let Some(Part::Card(_)) = part {
                        show(bounds, false, window);
                    }
                });
            })
    }

    /// Where the comment is, and what can be done with all of it.
    fn header(&self, index: usize, card: &Card, cx: &App) -> Div {
        let theme = cx.theme();
        let id = |part: &str| format!("row.{index}.{part}");
        let label = lines(&card.rows);
        // A line with only a bracket tells nothing. Code that the file has not
        // is shown below as a whole.
        let first = (card.code.iter().map(|line| line.trim()))
            .find(|line| card.state == Code::Same && line.contains(char::is_alphanumeric));
        let (ask, thread) = (Arc::clone(&self.ask), card.id.clone());
        let place = div()
            .id(SharedString::from(id("go")))
            .relative()
            .flex()
            .flex_1()
            .min_w(px(PLACE_WIDTH))
            .gap_2()
            .items_center()
            .cursor_pointer()
            .on_click(move |_: &ClickEvent, window, cx| {
                ask.send_from(window, cx, |_| Some(PaneEvent::Open(thread.clone())));
            })
            .child(
                (div().flex_none().text_color(theme.link))
                    .hover(|style| style.underline())
                    .child(label.clone()),
            )
            .child(
                (div().min_w_0().truncate())
                    .font_family(theme.mono_font_family.clone())
                    .text_size(px(SMALL))
                    .text_color(theme.muted_foreground)
                    .children(first.map(str::to_owned)),
            )
            .child(
                self.observer
                    .observe(Control::new(id("go"), Role::Button, label)),
            );
        let state = match card.state {
            Code::Same => None,
            Code::Changed => Some(("code changed", theme.warning)),
            Code::Missing => Some(("not in the file", theme.danger)),
        };
        let critical = (card.critical && !card.resolved).then_some(("critical", theme.danger));
        let topic = (card.topic).map(|topic| (topic.name(), theme.muted_foreground));
        let resolved = card.resolved.then_some(("resolved", theme.success));
        let tags = (critical
            .into_iter()
            .chain(topic)
            .chain(state)
            .chain(resolved))
        .map(|(text, color)| self.tag(index, text, color));
        let started = !card.entries.is_empty();
        let attach = (card.state != Code::Same)
            .then(|| self.target.clone().ok())
            .flatten()
            .map(|target| {
                self.icon(
                    id("attach"),
                    IconName::Link,
                    format!("Attach to {target}"),
                    PaneEvent::Attach(card.id.clone()),
                )
            });
        let reply = started.then(|| {
            self.icon(
                id("reply"),
                IconName::Reply,
                "Reply".into(),
                PaneEvent::Reply(card.id.clone()),
            )
        });
        let question = card.is_open_question() && card.asked.is_none() && card.draft.is_none();
        let ask = (self.assistant.as_deref().filter(|_| question)).map(|assistant| {
            self.icon(
                id("ask"),
                IconName::MessageCircleQuestionMark,
                format!("Ask {assistant}"),
                PaneEvent::Ask(card.id.clone()),
            )
        });
        let (icon, name) = if card.resolved {
            (IconName::RotateCcw, "Open Again")
        } else {
            (IconName::Check, "Resolve")
        };
        let resolve = started.then(|| {
            self.icon(
                id("resolve"),
                icon,
                name.into(),
                PaneEvent::Resolve(card.id.clone(), !card.resolved),
            )
        });
        let rest = (div().flex().flex_none().items_center().gap_1())
            .children(tags)
            .children(attach)
            .children(ask)
            .children(reply)
            .children(resolve);
        // Beside many tags there is no room for the place, so they go below it.
        (div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_1())
        .child(place)
        .child(rest)
    }

    /// What the assistant does about a question, or how that ended, with buttons
    /// that ask `again` or `stop` it.
    fn asked(
        &self,
        id: &str,
        asked: &Asked,
        (again, stop): (PaneEvent, PaneEvent),
        cx: &App,
    ) -> Div {
        let theme = cx.theme();
        let button = |part: &str, label: &'static str, event| {
            let id = format!("{id}.{part}");
            let button = Button::new(SharedString::from(id.clone()))
                .ghost()
                .label(label);
            self.observed(button, Control::new(id, Role::Button, label), event)
        };
        let (text, color, spinner, buttons) = match asked {
            Asked::Working(what) => {
                let color = theme.muted_foreground;
                let spinner = Spinner::new().with_size(Size::XSmall).color(color);
                (
                    what,
                    color,
                    Some(spinner),
                    vec![button("stop", "Stop", stop)],
                )
            }
            Asked::Failed(problem) => {
                let buttons = vec![
                    button("again", "Ask Again", again),
                    button("dismiss", "Dismiss", stop),
                ];
                (problem, theme.danger, None, buttons)
            }
            Asked::Done { result, held_back } => {
                let mut buttons = vec![button("dismiss", "Dismiss", stop)];
                if *held_back {
                    buttons.insert(0, button("again", "Review from Scratch", again));
                }
                (result, theme.muted_foreground, None, buttons)
            }
        };
        let control = Control::new(id.to_owned(), Role::Text, text.clone());
        // The buttons then come below. The text still shrinks to a narrower pane.
        let width = if text.len() > LONG_REPORT { 280. } else { 0. };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .text_size(px(SMALL))
            .children(spinner)
            .child(
                (div().relative().flex_1().flex_basis(px(width)).min_w_0())
                    .text_color(color)
                    .child(text.clone())
                    .child(self.observer.observe(control)),
            )
            .children(buttons)
    }

    fn tag(&self, index: usize, text: &'static str, color: Hsla) -> Div {
        (div().relative().flex_none().px_1())
            .text_size(px(SMALL))
            .text_color(color)
            .child(text)
            .child(self.observer.observe(Control::new(
                format!("row.{index}.tag.{}", text.replace(' ', "-")),
                Role::Text,
                text,
            )))
    }

    /// One remark, or the text field that changes it.
    fn said(
        &self,
        (index, n): (usize, usize),
        card: &Card,
        said: &Said,
        window: &Window,
        cx: &App,
    ) -> Div {
        let theme = cx.theme();
        let id = format!("row.{index}.said.{n}");
        let rewritten = (card.draft.as_ref()).is_some_and(|d| d.rewrites == Some(said.written));
        let edit = (said.own && !rewritten).then(|| {
            self.icon(
                format!("{id}.edit"),
                IconName::Pencil,
                "Edit".into(),
                PaneEvent::Rewrite(card.id.clone(), said.written),
            )
        });
        // Deleted, it would be forgotten and could be made again.
        let delete = if n == 0 && card.unasked && !card.resolved {
            self.icon(
                format!("{id}.dismiss"),
                IconName::X,
                "Dismiss: do not tell me this again".into(),
                PaneEvent::Dismiss(card.id.clone()),
            )
        } else {
            self.icon(
                format!("{id}.delete"),
                IconName::Trash,
                "Delete".into(),
                PaneEvent::Delete(card.id.clone(), said.written),
            )
        };
        let by = div()
            .flex()
            .items_center()
            .gap_1()
            .text_size(px(SMALL))
            .text_color(theme.muted_foreground)
            .child((div().flex_none().text_color(theme.foreground)).child(said.author.clone()))
            .child(div().flex_1().min_w_0().truncate().child(said.when.clone()))
            .children(edit)
            .child(delete);
        let text = if rewritten {
            self.field(index, card, "Save", window, cx)
        } else {
            let view = SharedString::from(format!("{}.{}", card.id, said.written));
            let view = TextView::markdown(view, keep_line_breaks(&said.text));
            let ask = Arc::clone(&self.ask);
            let follow = move |link, window: &mut Window, cx: &mut App| {
                ask.send_from(window, cx, |_| Some(PaneEvent::Follow(link)));
            };
            div()
                .relative()
                .child(formatted(view, follow, cx))
                .child(self.observer.observe(
                    Control::new(id, Role::Text, said.author.clone()).value(said.text.clone()),
                ))
        };
        div().flex().flex_col().child(by).child(text)
    }

    /// The text field of a card with its buttons.
    fn field(
        &self,
        index: usize,
        card: &Card,
        action: &'static str,
        window: &Window,
        cx: &App,
    ) -> Div {
        let Some(input) = self.fields.get(&card.id) else {
            return div();
        };
        let id = |part: &str| format!("row.{index}.{part}");
        let text = input.read(cx).value();
        let focused = input.read(cx).focus_handle(cx).is_focused(window);
        let empty = text.trim().is_empty();
        let (ask, thread) = (Arc::clone(&self.ask), card.id.clone());
        let (submit, submitted) = (Arc::clone(&self.ask), input.clone());
        let submit_thread = card.id.clone();
        let reason = empty.then(|| "Write something first".to_owned());
        let save = Button::new(SharedString::from(id("submit")))
            .xsmall()
            .primary()
            .label(action)
            .tooltip("Ctrl+Enter")
            .disabled(empty)
            .on_click(move |_, window, cx| {
                submit.send_from(window, cx, |cx| {
                    let text = submitted.read(cx).value().to_string();
                    Some(PaneEvent::Submit(submit_thread.clone(), text))
                });
            });
        // The answer goes to the last remark, not to one that is changed.
        let is_new = (card.draft.as_ref()).is_some_and(|draft| draft.rewrites.is_none());
        let question = (self.assistant.as_deref().filter(|_| is_new)).map(|assistant| {
            let label = format!("Ask {assistant}");
            let button = Button::new(SharedString::from(id("submit-ask")))
                .label(label.clone())
                .tooltip("Ctrl+Shift+Enter")
                .disabled(empty);
            let control =
                Control::new(id("submit-ask"), Role::Button, label).disabled_reason(reason.clone());
            let event = PaneEvent::SubmitAndAsk(card.id.clone(), text.to_string());
            self.observed(button, control, event)
        });
        let (wanted, this) = (Rc::clone(&self.wanted), Part::Field(card.id.clone()));
        let guard = self.guard.clone();
        let discard = Button::new(SharedString::from(id("discard")))
            .ghost()
            .label("Discard");
        div()
            .relative()
            .on_prepaint(move |bounds, window, _| {
                let _ = guard.call(|| {
                    let mut wanted = wanted.borrow_mut();
                    if wanted.take_if(|part| *part == this).is_some() {
                        show(bounds, true, window);
                    }
                });
            })
            .flex()
            .flex_col()
            .gap_1()
            .py_1()
            .child(
                div()
                    .relative()
                    .on_action(move |_: &Escape, window, cx| {
                        ask.send_from(window, cx, |_| Some(PaneEvent::Leave(thread.clone())));
                    })
                    .child(Textarea::new(input).small())
                    .child(
                        self.observer.observe(
                            Control::new(id("text"), Role::TextField, action)
                                .value(text.to_string())
                                .focused(focused),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child((div().relative().child(save)).child(self.observer.observe(
                        Control::new(id("submit"), Role::Button, action).disabled_reason(reason),
                    )))
                    .children(question)
                    .child(self.observed(
                        discard,
                        Control::new(id("discard"), Role::Button, "Discard"),
                        PaneEvent::Discard(card.id.clone()),
                    )),
            )
    }
}

/// The lines that a comment was made on, for when the file has others now.
fn code(card: &Card, cx: &App) -> Div {
    let theme = cx.theme();
    let indent = (card.code.iter().filter(|line| !line.trim().is_empty()))
        .map(|line| line.len() - line.trim_start().len());
    let indent = indent.min().unwrap_or(0);
    let lines = (card.code.iter()).map(|line| line.get(indent..).unwrap_or(line).to_owned());
    let more = (card.more > 0).then(|| format!("… {} more", card.more));
    div()
        .px_2()
        .py_1()
        .rounded(theme.radius)
        .bg(theme.muted)
        .overflow_hidden()
        .font_family(theme.mono_font_family.clone())
        .text_size(px(SMALL))
        .children(lines.chain(more).map(|line| {
            // An empty line is as high as the others.
            let line = if line.is_empty() { " ".into() } else { line };
            div().whitespace_nowrap().child(line)
        }))
}

/// Marks the line breaks of a text to be kept. Markdown would join the lines.
fn keep_line_breaks(text: &str) -> String {
    let mut code = false;
    let mut kept = String::with_capacity(text.len());
    for line in text.lines() {
        code ^= line.trim_start().starts_with("```");
        kept.push_str(line);
        kept.push_str(if code || line.is_empty() {
            "\n"
        } else {
            "  \n"
        });
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_breaks_are_kept_outside_of_code() {
        assert_eq!(
            keep_line_breaks("one\ntwo\n\n```\na\nb\n```\nthree"),
            "one  \ntwo  \n\n```\na\nb\n```  \nthree  \n"
        );
    }
}
