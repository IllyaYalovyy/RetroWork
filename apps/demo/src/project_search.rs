//! Native controls for the File Finder's Search Results document.

use gpui::{
    AnyElement, App, AppContext, ClickEvent, ClipboardEntry, ClipboardItem, Entity, Focusable,
    InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, Subscription, Window,
    component::{
        ActiveTheme, Selectable, Sizable,
        button::Button,
        input::{Input, InputEvent, InputState},
    },
    div, px, uniform_list,
};
use retrowork_file_finder::project_search::{
    FIELD_BYTES, FIELD_LIMIT_MESSAGE, FileHits, SearchEvent, SearchOptions, SearchResults,
};
use retrowork_platform::{ActivationContext, ActivationError, Dependency, Module, ModuleManifest};
use retrowork_workbench::{
    semantics::{Control, Role},
    views::{ViewContext, ViewRenderer, ViewRenderers},
};
use std::{
    cell::{Cell, RefCell},
    fmt::{self, Write as _},
    rc::Rc,
    sync::Arc,
};

/// Connects the search model to the workbench's native renderer registry.
pub(super) struct SearchResultsModule;

impl Module for SearchResultsModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(
            "retrowork.search-results-ui",
            "Search Results",
            semver::Version::new(0, 1, 0),
        )
        .depends_on(Dependency::literal(
            retrowork_workbench::views::MODULE_ID,
            "^0.1",
        ))
        .depends_on(Dependency::literal(
            retrowork_file_finder::MODULE_ID,
            "^0.1",
        ))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.require_service::<ViewRenderers>()?
            .register(cx, Renderer::default())
    }
}

const QUERY: &str = "project-search.query";
const INCLUDE: &str = "project-search.include";
const EXCLUDE: &str = "project-search.exclude";
const START: &str = "project-search.start";
const STOP: &str = "project-search.stop";
const SUMMARY: &str = "project-search.summary";
const FIELD_WARNING: &str = "project-search.field-warning";

#[derive(Clone, Copy)]
struct Toggle {
    id: &'static str,
    label: &'static str,
    field: fn(&mut SearchOptions) -> &mut bool,
}

const TOGGLES: [Toggle; 5] = [
    Toggle {
        id: "project-search.regex",
        label: "Regex",
        field: |form| &mut form.regex,
    },
    Toggle {
        id: "project-search.case",
        label: "Match case",
        field: |form| &mut form.case_sensitive,
    },
    Toggle {
        id: "project-search.word",
        label: "Whole word",
        field: |form| &mut form.whole_word,
    },
    Toggle {
        id: "project-search.all",
        label: "All open projects",
        field: |form| &mut form.all_projects,
    },
    Toggle {
        id: "project-search.generated",
        label: "Generated and dependencies",
        field: |form| &mut form.include_generated,
    },
];

#[derive(Default)]
struct Renderer {
    form: RefCell<Option<Form>>,
    focus: Cell<u64>,
}

struct Form {
    query: Entity<InputState>,
    include: Entity<InputState>,
    exclude: Entity<InputState>,
    toggles: Rc<RefCell<SearchOptions>>,
    limit_reached: Rc<Cell<bool>>,
    submit: Rc<RefCell<Rc<Submit>>>,
    _subscriptions: Vec<Subscription>,
}

type Submit = dyn Fn(&SearchEvent, &mut Window, &mut App);

impl Form {
    fn new(context: &mut ViewContext<'_, SearchEvent>, start: Rc<Submit>) -> Self {
        let limit_reached = Rc::new(Cell::new(false));
        let field = |placeholder: &'static str, window: &mut Window, app: &mut App| {
            let limit_reached = limit_reached.clone();
            app.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .validate(move |text, app| {
                        let fits = text.len() <= FIELD_BYTES;
                        if !fits && !limit_reached.replace(true) {
                            app.refresh_windows();
                        }
                        fits
                    })
            })
        };
        let query = field("Text to find", context.window, context.app);
        let include = field("Include files (e.g. *.rs)", context.window, context.app);
        let exclude = field("Exclude files (e.g. tests/**)", context.window, context.app);
        let toggles = Rc::new(RefCell::new(SearchOptions::default()));
        let options = read_form(&query, &include, &exclude, &toggles);
        let submit = Rc::new(RefCell::new(start));
        let options = Rc::new(options);
        let subscriptions = [&query, &include, &exclude]
            .into_iter()
            .map(|field| {
                let submit = submit.clone();
                let options = options.clone();
                let limit_reached = limit_reached.clone();
                context.window.subscribe(
                    field,
                    context.app,
                    move |_, event: &InputEvent, window, app| match event {
                        InputEvent::Change => {
                            limit_reached.set(false);
                            window.refresh();
                        }
                        InputEvent::PressEnter {
                            secondary: false, ..
                        } => {
                            let send = submit.borrow().clone();
                            send(&SearchEvent::Start(options(app)), window, app);
                        }
                        _ => {}
                    },
                )
            })
            .collect();
        Self {
            query,
            include,
            exclude,
            toggles,
            limit_reached,
            submit,
            _subscriptions: subscriptions,
        }
    }
}

fn read_form(
    query: &Entity<InputState>,
    include: &Entity<InputState>,
    exclude: &Entity<InputState>,
    toggles: &Rc<RefCell<SearchOptions>>,
) -> impl Fn(&App) -> SearchOptions + use<> {
    let (query, include, exclude, toggles) = (
        query.clone(),
        include.clone(),
        exclude.clone(),
        toggles.clone(),
    );
    move |app| SearchOptions {
        query: query.read(app).value().to_string(),
        include: include.read(app).value().to_string(),
        exclude: exclude.read(app).value().to_string(),
        ..toggles.borrow().clone()
    }
}

impl ViewRenderer for Renderer {
    type Model = SearchResults;

    fn controls(&self) -> &'static [&'static str] {
        &[
            QUERY,
            INCLUDE,
            EXCLUDE,
            START,
            STOP,
            SUMMARY,
            "project-search.regex",
            "project-search.case",
            "project-search.word",
            "project-search.all",
            "project-search.generated",
        ]
    }

    fn render(
        &self,
        model: &SearchResults,
        context: &mut ViewContext<'_, SearchEvent>,
    ) -> AnyElement {
        let start: Rc<Submit> =
            Rc::new(context.listener(START, |event: &SearchEvent| Some(event.clone())));
        let mut form = self.form.borrow_mut();
        let form = form.get_or_insert_with(|| Form::new(context, start.clone()));
        *form.submit.borrow_mut() = start.clone();
        if self.focus.replace(model.focus) != model.focus {
            let query = form.query.clone();
            context.window.defer(context.app, move |window, app| {
                query.update(app, |input, cx| {
                    input.focus(window, cx);
                    input.select_all(window, cx);
                });
            });
        }
        let options = read_form(&form.query, &form.include, &form.exclude, &form.toggles);
        let stop = context.listener(STOP, |_: &ClickEvent| Some(SearchEvent::Stop));
        let search = button(context, START, "Search", false, move |_, window, app| {
            start(&SearchEvent::Start(options(app)), window, app);
        });
        let stop = button(context, STOP, "Stop", false, stop);
        let toggles = TOGGLES.map(|toggle| {
            let state = form.toggles.clone();
            let selected = *(toggle.field)(&mut state.borrow_mut());
            button(
                context,
                toggle.id,
                toggle.label,
                selected,
                move |_, window, _| {
                    let mut options = state.borrow_mut();
                    let selected = (toggle.field)(&mut options);
                    *selected = !*selected;
                    window.refresh();
                },
            )
        });
        let warning = form.limit_reached.get().then(|| {
            div()
                .relative()
                .child(FIELD_LIMIT_MESSAGE)
                .child(context.observe(Control::new(
                    FIELD_WARNING,
                    Role::Text,
                    FIELD_LIMIT_MESSAGE,
                )))
        });
        let chrome = context.app.theme().muted;
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_2()
                    .py_2()
                    .bg(chrome)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(field(
                                context,
                                &form.query,
                                QUERY,
                                "Text to find",
                                &form.limit_reached,
                            ))
                            .child(search)
                            .child(stop),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(field(
                                context,
                                &form.include,
                                INCLUDE,
                                "Include files",
                                &form.limit_reached,
                            ))
                            .child(field(
                                context,
                                &form.exclude,
                                EXCLUDE,
                                "Exclude files",
                                &form.limit_reached,
                            )),
                    )
                    .child(div().flex().flex_wrap().gap_1().children(toggles))
                    .children(warning)
                    .child(div().relative().child(model.summary.clone()).child(
                        context.observe(Control::new(SUMMARY, Role::Text, model.summary.clone())),
                    )),
            )
            .child(results(model, context))
            .into_any_element()
    }
}

fn field(
    context: &ViewContext<'_, SearchEvent>,
    input: &Entity<InputState>,
    id: &str,
    label: &str,
    limit_reached: &Rc<Cell<bool>>,
) -> impl IntoElement + use<> {
    let state = input.read(context.app);
    let target = input.clone();
    let limit_reached = limit_reached.clone();
    let input = Input::new(input)
        .small()
        .on_paste(move |clipboard, window, app| {
            let state = target.read(app);
            let remaining = FIELD_BYTES - (state.text().len() - state.selected_range().len());
            let rejected = !clipboard_fits(clipboard, remaining);
            if rejected {
                limit_reached.set(true);
                window.refresh();
            }
            rejected
        });
    div().relative().flex_1().min_w_0().child(input).child(
        context.observe(
            Control::new(id, Role::TextField, label)
                .value(state.value().to_string())
                .focused(state.focus_handle(context.app).is_focused(context.window)),
        ),
    )
}

/// Checks what the clipboard will insert without building the combined string.
fn clipboard_fits(clipboard: &ClipboardItem, remaining: usize) -> bool {
    let mut budget = PasteBudget(remaining);
    for entry in clipboard.entries() {
        if let ClipboardEntry::String(text) = entry
            && budget.write_str(text.text()).is_err()
        {
            return false;
        }
    }
    // The widget uses file paths only when there is no plain text.
    if budget.0 != remaining {
        return true;
    }
    for entry in clipboard.entries() {
        if let ClipboardEntry::ExternalPaths(paths) = entry {
            for path in paths.paths() {
                // On Unix, replacing invalid UTF-8 with U+FFFD cannot shorten the bytes.
                if cfg!(unix) && path.as_os_str().len() > budget.0 {
                    return false;
                }
                if write!(budget, "{}", path.display()).is_err() {
                    return false;
                }
            }
        }
    }
    true
}

/// Counts display bytes and stops formatting as soon as the field is full.
struct PasteBudget(usize);

impl fmt::Write for PasteBudget {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.0 = self.0.checked_sub(text.len()).ok_or(fmt::Error)?;
        Ok(())
    }
}

fn button<F: Fn(&ClickEvent, &mut Window, &mut App) + 'static>(
    context: &mut ViewContext<'_, SearchEvent>,
    id: &'static str,
    label: &'static str,
    selected: bool,
    click: F,
) -> impl IntoElement + use<F> {
    let focus = context.focus_handle(id);
    div()
        .relative()
        .child(
            Button::new(id)
                .track_focus(&focus)
                .small()
                .label(label)
                .selected(selected)
                .on_click(click),
        )
        .child(
            context.observe(
                Control::new(id, Role::Button, label)
                    .selected(selected)
                    .focused(focus.is_focused(context.window)),
            ),
        )
}

/// One virtual list row, with a header followed by the matches of each file.
struct Row {
    file: Arc<FileHits>,
    hit: Option<usize>,
}

fn results(
    model: &SearchResults,
    context: &mut ViewContext<'_, SearchEvent>,
) -> impl IntoElement + use<> {
    let rows: Vec<_> = model
        .files
        .iter()
        .flat_map(|file| {
            std::iter::once(None)
                .chain((0..file.hits.len()).map(Some))
                .map(|hit| Row {
                    file: file.clone(),
                    hit,
                })
        })
        .collect();
    let send = Rc::new(
        context.listener("project-search.open", |event: &SearchEvent| {
            Some(event.clone())
        }),
    );
    let observer = context.observer();
    let generation = model.generation;
    uniform_list(
        ("search-results", generation),
        rows.len(),
        move |range, _, app| {
            range
                .map(|index| {
                    let Row { file, hit } = &rows[index];
                    let base = div()
                        .relative()
                        .h(px(24.))
                        .w_full()
                        .flex()
                        .items_center()
                        .px_2()
                        .overflow_hidden()
                        .whitespace_nowrap();
                    if let Some(hit) = hit {
                        let hit = &file.hits[*hit];
                        let label = format!("{}  {}", hit.point, hit.preview);
                        let event = SearchEvent::Open {
                            generation,
                            path: file.path.clone(),
                            point: hit.point,
                        };
                        let send = send.clone();
                        let id = format!("project-search.match.{index}");
                        let hover = app.theme().accent;
                        base.id(SharedString::from(id.clone()))
                            .pl_4()
                            .cursor_pointer()
                            .hover(|style| style.bg(hover))
                            .child(label.clone())
                            .child(observer.observe(Control::new(id, Role::Row, label)))
                            .on_click(move |_, window, app| send(&event, window, app))
                            .into_any_element()
                    } else {
                        let path = file.path.strip_prefix(&file.root).unwrap_or(&file.path);
                        let label = format!("{} / {}", file.project, path.display());
                        base.bg(app.theme().secondary)
                            .child(label.clone())
                            .child(observer.observe(Control::new(
                                format!("project-search.file.{index}"),
                                Role::Text,
                                label,
                            )))
                            .into_any_element()
                    }
                })
                .collect()
        },
    )
    .flex_1()
    .min_h_0()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{ffi::OsString, os::unix::ffi::OsStringExt, path::PathBuf};

    #[test]
    fn clipboard_paths_use_their_actual_lossy_display_length() {
        let mut name = vec![b'a'; 1_500];
        name[750] = 0xff;
        let path = PathBuf::from(OsString::from_vec(name));
        let clipboard = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(gpui::ExternalPaths(
                vec![path, PathBuf::from("tail")].into(),
            ))],
        };
        let display_len = clipboard.text().unwrap().len();
        assert_eq!(display_len, 1_506);
        assert!(clipboard_fits(&clipboard, display_len));
        assert!(!clipboard_fits(&clipboard, display_len - 1));
        assert!(clipboard_fits(&clipboard, FIELD_BYTES));

        let mut with_text = clipboard;
        with_text
            .entries
            .extend(ClipboardItem::new_string("ok".into()).entries);
        assert!(clipboard_fits(&with_text, 2));
        assert!(!clipboard_fits(&with_text, 1));
    }
}
