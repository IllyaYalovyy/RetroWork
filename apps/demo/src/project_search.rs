//! Native controls for the File Finder's Search Results document.

use gpui::{
    AnyElement, App, AppContext, ClickEvent, ClipboardEntry, ClipboardItem, Entity, Focusable,
    InteractiveElement, IntoElement, ListAlignment, ListState, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window,
    component::{
        ActiveTheme, Selectable, Sizable,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        diff::{Diff, DiffState},
        input::{Input, InputEvent, InputState},
    },
    div, list,
    prelude::FluentBuilder as _,
    px, uniform_list,
};
use retrowork_file_finder::project_search::{
    FIELD_BYTES, FIELD_LIMIT_MESSAGE, FileHits, Review, SearchEvent, SearchOptions, SearchResults,
};
use retrowork_platform::{
    ActivationContext, ActivationError, Dependency, Module, ModuleManifest, RowKind,
};
use retrowork_workbench::{
    semantics::{Control, Role},
    views::{ViewContext, ViewRenderer, ViewRenderers, row_icon, workspace_diff},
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
const REPLACEMENT: &str = "project-replace.text";
const PREVIEW: &str = "project-replace.preview";
const APPLY: &str = "project-replace.apply";
const CANCEL: &str = "project-replace.cancel";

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
    review: RefCell<Option<ReviewUi>>,
}

struct Form {
    query: Entity<InputState>,
    include: Entity<InputState>,
    exclude: Entity<InputState>,
    replacement: Entity<InputState>,
    toggles: Rc<RefCell<SearchOptions>>,
    limit_reached: Rc<Cell<bool>>,
    submit: Rc<RefCell<Rc<SubmitForm>>>,
    _subscriptions: Vec<Subscription>,
}

enum FormAction {
    Changed,
    Submit,
}

type SubmitForm = dyn Fn(FormAction, &mut Window, &mut App);

impl Form {
    fn new(context: &mut ViewContext<'_, SearchEvent>) -> Self {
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
        let replacement = field(
            "Replace with (empty deletes the match)",
            context.window,
            context.app,
        );
        let toggles = Rc::new(RefCell::new(SearchOptions::default()));
        let idle: Rc<SubmitForm> = Rc::new(|_, _, _| {});
        let submit = Rc::new(RefCell::new(idle));
        let subscriptions = [&query, &include, &exclude, &replacement]
            .into_iter()
            .map(|field| {
                let submit = submit.clone();
                let limit_reached = limit_reached.clone();
                let mut previous = field.read(context.app).value();
                context.window.subscribe(
                    field,
                    context.app,
                    move |field, event: &InputEvent, window, app| match event {
                        InputEvent::Change => {
                            limit_reached.set(false);
                            window.refresh();
                            let value = field.read(app).value();
                            if value != previous {
                                previous = value;
                                let send = submit.borrow().clone();
                                send(FormAction::Changed, window, app);
                            }
                        }
                        InputEvent::PressEnter {
                            secondary: false, ..
                        } => {
                            let send = submit.borrow().clone();
                            send(FormAction::Submit, window, app);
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
            replacement,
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
        let (submit_id, submit_label) = if model.replacing {
            (PREVIEW, "Preview")
        } else {
            (START, "Search")
        };
        let send = context.listener(submit_id, |event: &SearchEvent| Some(event.clone()));
        let changed = context.component_listener("project-search.inputs", |_: &()| {
            Some(SearchEvent::InputsChanged)
        });
        let mut form = self.form.borrow_mut();
        let form = form.get_or_insert_with(|| Form::new(context));
        let options = read_form(&form.query, &form.include, &form.exclude, &form.toggles);
        let replacing = model.replacing;
        let replacement = model.replacing.then(|| form.replacement.clone());
        let submit: Rc<SubmitForm> = Rc::new(move |action, window, app| {
            if matches!(action, FormAction::Changed) {
                if replacing {
                    changed(&(), window, app);
                } else {
                    window.refresh();
                }
                return;
            }
            let options = options(app);
            let event = match &replacement {
                Some(replacement) => {
                    SearchEvent::Preview(options, replacement.read(app).value().to_string())
                }
                None => SearchEvent::Start(options),
            };
            send(&event, window, app);
        });
        *form.submit.borrow_mut() = submit.clone();
        if self.focus.replace(model.focus) != model.focus {
            let focus_replacement =
                model.replacing && !form.query.read(context.app).value().is_empty();
            let input = if focus_replacement {
                form.replacement.clone()
            } else {
                form.query.clone()
            };
            context.window.defer(context.app, move |window, app| {
                input.update(app, |input, cx| {
                    if focus_replacement {
                        input.set_cursor_position(input.cursor_position(), window, cx);
                    } else {
                        input.focus(window, cx);
                        input.select_all(window, cx);
                    }
                });
            });
        }
        let stop = context.listener(STOP, |_: &ClickEvent| Some(SearchEvent::Stop));
        let search = (!model.editing).then(|| {
            button(context, submit_id, submit_label, false, {
                let submit = submit.clone();
                move |_, window, app| submit(FormAction::Submit, window, app)
            })
        });
        let stop = button(context, STOP, "Stop", false, stop);
        let toggles = TOGGLES.map(|toggle| {
            let state = form.toggles.clone();
            let selected = *(toggle.field)(&mut state.borrow_mut());
            button(context, toggle.id, toggle.label, selected, {
                let submit = submit.clone();
                move |_, window, app| {
                    let mut options = state.borrow_mut();
                    let selected = (toggle.field)(&mut options);
                    *selected = !*selected;
                    drop(options);
                    submit(FormAction::Changed, window, app);
                }
            })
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
        let decisions = model.review.as_ref().map(|_| {
            let generation = model.generation;
            let cancel = context.listener(CANCEL, move |_: &ClickEvent| {
                Some(SearchEvent::Cancel(generation))
            });
            let apply = context.listener(APPLY, move |_: &ClickEvent| {
                Some(SearchEvent::Apply(generation))
            });
            div()
                .flex()
                .gap_2()
                .child(button(context, CANCEL, "Cancel Preview", false, cancel))
                .child(button(context, APPLY, "Apply Replacement", false, apply))
        });
        let replacement = model.replacing.then(|| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(field(
                    context,
                    &form.replacement,
                    REPLACEMENT,
                    "Replace with",
                    &form.limit_reached,
                ))
                .children(decisions)
        });
        let skipped = (!model.skipped.is_empty()).then(|| {
            div()
                .id("project-replace.skipped")
                .max_h(px(90.))
                .overflow_y_scroll()
                .children(model.skipped.iter().enumerate().map(|(i, message)| {
                    div()
                        .relative()
                        .child(message.clone())
                        .child(context.observe(Control::new(
                            format!("project-replace.skipped.{i}"),
                            Role::Text,
                            message.clone(),
                        )))
                }))
        });
        let body = if let Some(review) = &model.review {
            self.render_review(model, review, context)
        } else {
            self.review.borrow_mut().take();
            results(model, context).into_any_element()
        };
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
                            .children(search)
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
                    .children(replacement)
                    .children(warning)
                    .child(div().relative().child(model.summary.clone()).child(
                        context.observe(Control::new(SUMMARY, Role::Text, model.summary.clone())),
                    ))
                    .children(skipped),
            )
            .child(body)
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
                .when(id == APPLY, |button| button.primary())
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

fn rows(files: &[Arc<FileHits>]) -> Vec<Row> {
    files
        .iter()
        .flat_map(|file| {
            std::iter::once(None)
                .chain((0..file.hits.len()).map(Some))
                .map(|hit| Row {
                    file: file.clone(),
                    hit,
                })
        })
        .collect()
}

struct ReviewUi {
    generation: u64,
    files: Rc<Vec<Arc<FileHits>>>,
    selection: Rc<Review>,
    list: ListState,
    diff: Result<Entity<DiffState>, String>,
}

impl Renderer {
    fn render_review(
        &self,
        model: &SearchResults,
        review: &Rc<Review>,
        context: &mut ViewContext<'_, SearchEvent>,
    ) -> AnyElement {
        let rows = rows(&model.files);
        let mut cached = self.review.borrow_mut();
        let generation = model.generation;
        let same_scan = cached.as_ref().filter(|cached| {
            cached.generation == generation && Rc::ptr_eq(&cached.files, &model.files)
        });
        if same_scan.is_none_or(|cached| !Rc::ptr_eq(&cached.selection, review)) {
            let list = same_scan.map_or_else(
                || ListState::new(rows.len(), ListAlignment::Top, px(100.)),
                |cached| cached.list.clone(),
            );
            let previews: Vec<_> = model
                .files
                .iter()
                .filter_map(|file| review.diff(file))
                .collect();
            let diff = workspace_diff(&previews, context.app).map_err(|error| error.to_string());
            *cached = Some(ReviewUi {
                generation,
                files: model.files.clone(),
                selection: review.clone(),
                list,
                diff,
            });
        }
        let cached = cached.as_ref().expect("replacement review initialized");
        let observer = context.observer();
        let state = cached.list.clone();
        let send = Rc::new(
            context.component_listener("project-replace.selection", |event: &SearchEvent| {
                Some(event.clone())
            }),
        );
        let selection = review.clone();
        let checklist = list(state, {
            let observer = observer.clone();
            move |index, _, app| {
                let Row { file, hit } = &rows[index];
                let (id, label, selected, mixed) = if let Some(hit) = *hit {
                    let (before, after) = file
                        .substitution(hit)
                        .expect("review includes substitutions");
                    (
                        format!("project-replace.match.{index}"),
                        format!("{}  {before:?} → {after:?}", file.hits[hit].point),
                        selection.includes(file, hit),
                        false,
                    )
                } else {
                    let path = file.path.strip_prefix(&file.root).unwrap_or(&file.path);
                    let all = (0..file.hits.len()).all(|hit| selection.includes(file, hit));
                    (
                        format!("project-replace.file.{index}"),
                        format!("{} / {}", file.project, path.display()),
                        all,
                        !all && selection.includes_file(file),
                    )
                };
                let path = file.path.clone();
                let hit = *hit;
                let send = send.clone();
                let checkbox_id =
                    SharedString::from(format!("{generation}.{}.{hit:?}", path.display()));
                let control =
                    Control::new(id.clone(), Role::Button, label.clone()).selected(selected);
                let control = if mixed {
                    control.value("Some matches included")
                } else {
                    control
                };
                div()
                    .relative()
                    .px_2()
                    .py_1()
                    .when(hit.is_some(), |row| row.pl_5())
                    .when(hit.is_none(), |row| row.bg(app.theme().secondary))
                    .child(
                        Checkbox::new(checkbox_id)
                            .small()
                            .w_full()
                            .checked(selected)
                            .indeterminate(mixed)
                            .label(SharedString::from(label.clone()))
                            .on_change(move |include, window, app| {
                                send(
                                    &SearchEvent::Include {
                                        generation,
                                        path: path.clone(),
                                        hit,
                                        include: *include,
                                    },
                                    window,
                                    app,
                                );
                            }),
                    )
                    .child(observer.observe(control))
                    .into_any_element()
            }
        });
        let diff = match &cached.diff {
            Ok(state) => {
                let header_state = state.clone();
                Diff::new(state)
                    .syntax_highlight(false)
                    .render_header(move |file, _, app| {
                        let path = file.path().to_string();
                        let counts = format!("+{} −{}", file.additions(), file.deletions());
                        div()
                            .relative()
                            .flex()
                            .justify_between()
                            .gap_2()
                            .min_w_0()
                            .child(div().truncate().child(path.clone()))
                            .child(div().flex_shrink_0().child(counts.clone()))
                            .child(
                                observer.observe(
                                    Control::new(
                                        format!("project-replace.diff.{path}"),
                                        Role::Text,
                                        path,
                                    )
                                    .selected(header_state.read(app).is_file_collapsed(file.path()))
                                    .value(counts),
                                ),
                            )
                    })
                    .size_full()
                    .into_any_element()
            }
            Err(error) => div()
                .child(format!("Cannot display file diff: {error}"))
                .into_any_element(),
        };
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .w_1_2()
                    .min_w_0()
                    .h_full()
                    .border_r_1()
                    .border_color(context.app.theme().border)
                    .child(checklist.size_full()),
            )
            .child(div().flex_1().min_w_0().h_full().child(diff))
            .into_any_element()
    }
}

fn results(
    model: &SearchResults,
    context: &mut ViewContext<'_, SearchEvent>,
) -> impl IntoElement + use<> {
    let rows = rows(&model.files);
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
                        .gap_1()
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
                            .child(row_icon(RowKind::Match))
                            .child(label.clone())
                            .child(observer.observe(Control::new(id, Role::Row, label)))
                            .on_click(move |_, window, app| send(&event, window, app))
                            .into_any_element()
                    } else {
                        let path = file.path.strip_prefix(&file.root).unwrap_or(&file.path);
                        let label = format!("{} / {}", file.project, path.display());
                        base.bg(app.theme().secondary)
                            .child(row_icon(file.kind))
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
