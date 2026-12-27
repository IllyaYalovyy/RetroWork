//! The Keyboard Shortcuts document and its keymap file control.

use std::{cell::RefCell, rc::Rc};

use gpui::{
    AnyElement, AppContext as _, ClickEvent, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription,
    component::{
        Disableable as _, Sizable as _,
        button::Button,
        input::{Input, InputEvent, InputState},
        kbd::Kbd,
        scroll::ScrollableElement as _,
    },
    div, px,
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandError, CommandId, DocumentFactory,
    DocumentKind, FocusTarget, KeyChord, MenuId, NativeModel, NativeProvider, OpenedDocument,
    Settings, Shell, Tone,
    core::{MENU_START, MENU_TOOLS},
};
use serde_json::Value;

use crate::{
    keymap::{FILE_NAME, Keymap, ShortcutRow},
    semantics::{Control, Role},
    theme::{border_light, hover, text, text_muted, tone},
    views::{ViewContext, ViewRenderer, ViewRenderers},
};

const DOCUMENT: &str = "workbench.shortcuts";
const RESOURCE: &str = "all";
const COMMAND: &str = "workbench.show-shortcuts";
const TITLE: &str = "Keyboard Shortcuts";
const OPEN: &str = "open-keymap";
const SEARCH: &str = "shortcut-search";

pub(crate) fn contribute(
    cx: &mut ActivationContext<'_>,
    renderers: &ViewRenderers,
) -> Result<(), ActivationError> {
    let command = CommandId::literal(COMMAND);
    cx.command(command.clone(), TITLE, |cx| {
        cx.shell
            .open_document(DocumentKind::literal(DOCUMENT), RESOURCE);
        Ok(())
    })?;
    cx.command_keywords(
        &CommandId::literal(COMMAND),
        &["keymap", "keys", "bindings", "hotkeys"],
    )?;
    cx.menu_item(
        MenuId::literal(MENU_TOOLS),
        "keyboard-shortcuts",
        TITLE,
        command.clone(),
        None,
        900,
    )?;
    let start = MenuId::literal(MENU_START);
    cx.menu_item(
        start,
        "keyboard-shortcuts",
        TITLE,
        command.clone(),
        None,
        202,
    )?;
    cx.key_binding("ctrl-alt-shift-k", command, None)?;
    let settings = cx.require_service::<Settings>()?;
    let keymap = Rc::new(Keymap::new(settings.watch_user_file(FILE_NAME)));
    cx.document_factory(
        DocumentKind::literal(DOCUMENT),
        Rc::new(Shortcuts(Rc::clone(&keymap))),
    )?;
    cx.provide(keymap)?;
    renderers.register(cx, ShortcutsRenderer::default())
}

struct Shortcuts(Rc<Keymap>);

impl DocumentFactory for Shortcuts {
    fn open(
        &self,
        resource: &str,
        _: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        if resource != RESOURCE {
            return Err(CommandError::failed(format!(
                "unknown shortcuts document {resource}"
            )));
        }
        Ok(OpenedDocument {
            title: TITLE.into(),
            provider: Rc::new(Self(Rc::clone(&self.0))),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ShortcutModel {
    rows: Rc<Vec<ShortcutRow>>,
    problems: Vec<String>,
    file: Option<String>,
}

/// What the user asked for in the document.
#[derive(Clone, Debug, PartialEq)]
enum Request {
    /// The keymap file in the editor.
    OpenFile,
    /// Another shortcut for the command with these arguments.
    Change(CommandId, Option<Value>),
}

impl NativeModel for ShortcutModel {
    type Event = Request;
}

impl NativeProvider for Shortcuts {
    type Model = ShortcutModel;

    fn model(&self, _: &Shell) -> ShortcutModel {
        ShortcutModel {
            rows: self.0.rows(),
            problems: self.0.problems(),
            file: self.0.file.as_ref().map(|file| file.display().to_string()),
        }
    }

    fn handle_native(
        &self,
        request: &Request,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        match request {
            Request::OpenFile => {
                let file = self.0.create_file().map_err(CommandError::failed)?;
                let resource = file.to_str().ok_or_else(|| {
                    CommandError::failed(format!(
                        "Cannot open {}: the editor requires a UTF-8 path",
                        file.display()
                    ))
                })?;
                cx.shell
                    .open_document(DocumentKind::literal("projects.source"), resource);
            }
            Request::Change(command, args) => {
                let target = FocusTarget::ShortcutOf(command.clone(), args.clone());
                cx.shell.request_focus(target);
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct ShortcutsRenderer {
    search: RefCell<Option<(Entity<InputState>, Subscription)>>,
}

impl ViewRenderer for ShortcutsRenderer {
    type Model = ShortcutModel;

    fn controls(&self) -> &'static [&'static str] {
        &[OPEN, SEARCH]
    }

    fn render(&self, model: &ShortcutModel, context: &mut ViewContext<'_, Request>) -> AnyElement {
        let mut search = self.search.borrow_mut();
        let (input, _) = search.get_or_insert_with(|| {
            let input = context.app.new(|cx| {
                InputState::new(context.window, cx).placeholder("Filter by command or key")
            });
            let subscription = context.window.subscribe(
                &input,
                context.app,
                |_, event: &InputEvent, window, _| {
                    if matches!(event, InputEvent::Change) {
                        window.refresh();
                    }
                },
            );
            (input, subscription)
        });
        let focused = input
            .read(context.app)
            .focus_handle(context.app)
            .is_focused(context.window);
        let query = input.read(context.app).value();
        let needle = query.trim().to_lowercase();
        let rows = (model.rows.iter()).filter(|row| needle.is_empty() || mentions(row, &needle));
        let observer = context.observer();
        let enabled = model.file.is_some();
        let open = Button::new(OPEN)
            .small()
            .label("Open Keymap File")
            .disabled(!enabled)
            .on_click(context.component_listener(OPEN, |_: &ClickEvent| Some(Request::OpenFile)));
        let reason = (!enabled).then(|| "No user keymap file is configured".into());
        let diagnostics = div()
            .id("keymap-diagnostics")
            .max_h(px(98.))
            .overflow_y_scroll()
            .children(model.problems.iter().enumerate().map(|(index, problem)| {
                div()
                    .relative()
                    .px_2()
                    .text_color(tone(Tone::Warning))
                    .child(problem.clone())
                    .child(observer.observe(Control::new(
                        format!("keymap-problem.{index}"),
                        Role::Text,
                        problem.clone(),
                    )))
            }));
        div()
            .size_full()
            .flex()
            .flex_col()
            .text_color(text())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .p_2()
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .child(Input::new(input).small())
                            .child(
                                context.observe(
                                    Control::new(
                                        SEARCH,
                                        Role::TextField,
                                        "Filter by command or key",
                                    )
                                    .focused(focused)
                                    .value(query.to_string()),
                                ),
                            ),
                    )
                    .child(
                        div().relative().child(open).child(
                            context.observe(
                                Control::new(OPEN, Role::Button, "Open Keymap File")
                                    .disabled_reason(reason),
                            ),
                        ),
                    ),
            )
            .child(diagnostics)
            .child(
                columns(
                    "Command".into(),
                    "Where".into(),
                    div().child("Shortcut"),
                    "",
                )
                .text_color(text_muted()),
            )
            .child(
                div()
                    .id("keyboard-shortcuts-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .children(rows.map(|row| {
                        let entry = &row.entry;
                        let id = format!("shortcut.{}", entry.id);
                        let (command, args) = (entry.command.clone(), entry.args.clone());
                        let change = context.component_listener(&id, move |_: &ClickEvent| {
                            Some(Request::Change(command.clone(), args.clone()))
                        });
                        columns(
                            entry.name.clone(),
                            entry.place.clone(),
                            keys(row),
                            if row.by_user.contains(&true) {
                                "Changed"
                            } else {
                                ""
                            },
                        )
                        .id(SharedString::from(id.clone()))
                        .hover(|row| row.bg(hover()))
                        .cursor_pointer()
                        .on_click(change)
                        .child(
                            observer.observe(
                                Control::new(id, Role::Property, entry.name.clone())
                                    .value(row.summary()),
                            ),
                        )
                    })),
            )
            .into_any_element()
    }
}

/// Whether the name, place, id or a shortcut of `row` contains `needle`, which
/// is in lower case.
fn mentions(row: &ShortcutRow, needle: &str) -> bool {
    let entry = &row.entry;
    entry.path().to_lowercase().contains(needle)
        || entry.title.to_lowercase().contains(needle)
        || entry.id.contains(needle)
        || (row.keys.iter().flatten()).any(|key| {
            key.as_str().contains(needle) || key.display().to_lowercase().contains(needle)
        })
}

/// The shortcuts of a row, once when they are the same everywhere.
fn keys(row: &ShortcutRow) -> gpui::Div {
    let [workbench, editor] = &row.keys;
    let part = |keys: &[KeyChord], place: &'static str| {
        (!keys.is_empty()).then(|| {
            div()
                .flex()
                .gap_1()
                .children(keys.iter().map(|key| Kbd::label(key.display())))
                .children((workbench != editor).then_some(place))
        })
    };
    let both = workbench == editor;
    div()
        .flex()
        .gap_3()
        .text_color(text_muted())
        .children(part(editor, "in the editor"))
        .children(if both {
            None
        } else {
            part(workbench, "elsewhere")
        })
}

fn columns(command: String, place: String, keys: gpui::Div, note: &'static str) -> gpui::Div {
    div()
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap_3()
        .h(px(26.))
        .px_2()
        .border_b_1()
        .border_color(border_light())
        .child(div().flex_1().min_w_0().truncate().child(command))
        .child(
            (div().w(px(170.)).flex_none().truncate())
                .text_color(text_muted())
                .child(place),
        )
        .child(keys.w(px(300.)).flex_none().overflow_hidden())
        .child(
            (div().w(px(60.)).flex_none())
                .text_color(text_muted())
                .child(note),
        )
}
