//! The Keyboard Shortcuts document and its keymap file control.

use std::{cell::RefCell, fs, io, rc::Rc};

use gpui::{
    AnyElement, AppContext as _, ClickEvent, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription,
    component::{
        Disableable as _,
        button::Button,
        input::{Input, InputEvent, InputState},
    },
    div, px,
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandError, CommandId, DocumentFactory,
    DocumentKind, MenuId, NativeModel, NativeProvider, OpenedDocument, Settings, Shell, Tone,
    core::MENU_TOOLS,
};

use crate::{
    keymap::{FILE_NAME, Keymap, ShortcutRow},
    semantics::{Control, Role},
    theme::{border_light, text, text_muted, tone},
    views::{ViewContext, ViewRenderer, ViewRenderers},
};

const DOCUMENT: &str = "workbench.shortcuts";
const RESOURCE: &str = "all";
const COMMAND: &str = "workbench.show-shortcuts";
const TITLE: &str = "Keyboard Shortcuts";
const OPEN: &str = "open-keymap";
const SEARCH: &str = "shortcut-search";
const TEMPLATE: &str = "# RetroWork user keymap. Use one assignment per line.\n\
    # workbench.\"workbench.show-shortcuts\" = \"ctrl-alt-shift-k\"\n\
    # editor.\"workbench.show-shortcuts\" = false\n";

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
    cx.menu_item(
        MenuId::literal(MENU_TOOLS),
        "keyboard-shortcuts",
        TITLE,
        command.clone(),
        None,
        900,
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

#[derive(Clone, Debug, PartialEq)]
struct OpenKeymap;

impl NativeModel for ShortcutModel {
    type Event = OpenKeymap;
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
        _: &OpenKeymap,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let file = self
            .0
            .file
            .as_ref()
            .ok_or_else(|| CommandError::failed("No user keymap file is configured"))?;
        let resource = file.to_str().ok_or_else(|| {
            CommandError::failed(format!(
                "Cannot open {}: the editor requires a UTF-8 path",
                file.display()
            ))
        })?;
        let describe =
            |error: io::Error| CommandError::failed(format!("{}: {error}", file.display()));
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder).map_err(describe)?;
        }
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(file)
        {
            Ok(mut created) => {
                use std::io::Write as _;
                created.write_all(TEMPLATE.as_bytes()).map_err(describe)?;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(describe(error)),
        }
        cx.shell
            .open_document(DocumentKind::literal("projects.source"), resource);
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

    fn render(
        &self,
        model: &ShortcutModel,
        context: &mut ViewContext<'_, OpenKeymap>,
    ) -> AnyElement {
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
        let rows = model.rows.iter().filter(|row| {
            needle.is_empty()
                || row.title.to_lowercase().contains(&needle)
                || row.id.as_str().contains(&needle)
                || row.search_keys.to_lowercase().contains(&needle)
        });
        let observer = context.observer();
        let enabled = model.file.is_some();
        let open = Button::new(OPEN)
            .label("Open Keymap File")
            .disabled(!enabled)
            .on_click(context.component_listener(OPEN, |_: &ClickEvent| Some(OpenKeymap)));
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
                        div().relative().child(open).child(
                            context.observe(
                                Control::new(OPEN, Role::Button, "Open Keymap File")
                                    .disabled_reason(reason),
                            ),
                        ),
                    )
                    .child(
                        div().relative().flex_1().child(Input::new(input)).child(
                            context.observe(
                                Control::new(SEARCH, Role::TextField, "Filter by command or key")
                                    .focused(focused)
                                    .value(query.to_string()),
                            ),
                        ),
                    ),
            )
            .child(diagnostics)
            .child(columns("Command", "Workbench", "Editor").text_color(text_muted()))
            .child(
                div()
                    .id("keyboard-shortcuts-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows.map(|row| {
                        columns(
                            div()
                                .child(row.title.clone())
                                .child(div().text_color(text_muted()).child(row.id.to_string())),
                            row.keys[0].clone(),
                            row.keys[1].clone(),
                        )
                        .child(
                            observer.observe(
                                Control::new(
                                    format!("shortcut.{}", row.id),
                                    Role::Property,
                                    row.title.clone(),
                                )
                                .value(format!(
                                    "Workbench: {} · Editor: {}",
                                    row.keys[0], row.keys[1]
                                )),
                            ),
                        )
                    })),
            )
            .into_any_element()
    }
}

fn columns(
    command: impl IntoElement,
    workbench: impl IntoElement,
    editor: impl IntoElement,
) -> gpui::Div {
    div()
        .relative()
        .flex()
        .gap_2()
        .p_2()
        .border_b_1()
        .border_color(border_light())
        .child(div().flex_1().min_w_0().child(command))
        .child(div().w_1_4().child(workbench))
        .child(div().w_1_4().child(editor))
}
