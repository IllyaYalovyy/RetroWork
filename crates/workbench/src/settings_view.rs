//! The Settings document: every registered setting with its value in effect,
//! where that value came from and what the setting does.
//!
//! The list is drawn with the component library's settings layout, one group
//! per module; its search field filters the settings by key, description,
//! value, source and module. Two buttons open the user and the project
//! settings file in the editor, creating a commented file first if needed.
//! Values are changed by editing those files; the platform applies saved
//! changes at once.
//!
//! | Id (under `doc.`) | Element |
//! |---|---|
//! | `open-user`, `open-project` | buttons that open a settings file |
//! | `files` | the two file paths |
//! | `search` | the search field; its typed text is not reported |
//! | `setting.<key>` | a listed setting; value is `VALUE (SOURCE)` and any restart note |
//! | `problem.<n>` | why a settings file is not applied |

use std::{path::PathBuf, rc::Rc};

use gpui::{
    AnyElement, ClickEvent, InteractiveElement, IntoElement, ParentElement, SharedString, Styled,
    component::{
        Disableable as _,
        button::Button,
        setting::{
            SettingField, SettingGroup, SettingItem, SettingPage, Settings as SettingsLayout,
        },
    },
    div, px,
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandError, CommandId, DocumentFactory,
    DocumentKind, MenuId, ModuleDirectory, NativeModel, NativeProvider, OpenedDocument,
    SettingEntry, SettingSource, Settings, Shell, core::MENU_FILE,
};

use crate::{
    semantics::{Control, Role},
    theme::{text, text_muted, tone},
    views::{Observer, ViewContext, ViewRenderer, ViewRenderers},
};

/// Document kind of the Settings document.
pub const DOCUMENT_SETTINGS: &str = "workbench.settings";
/// The only resource of the Settings document.
pub const SETTINGS_RESOURCE: &str = "all";
/// Opens the Settings document (File > Settings…, Ctrl+, or Ctrl+Alt+P).
pub const COMMAND_SHOW_SETTINGS: &str = "workbench.show-settings";
/// The Editor module's document kind for a file; settings files open as one.
const SOURCE_DOCUMENT: &str = "projects.source";
/// Width of the settings sidebar, which holds the search field at its top.
const SIDEBAR_WIDTH: f32 = 220.;
/// Height of the sidebar header around the search field.
const SEARCH_HEIGHT: f32 = 56.;

/// The settings of one module.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsGroup {
    /// The module's name.
    pub title: String,
    /// The module's settings, in display order.
    pub entries: Vec<SettingEntry>,
}

/// What the Settings document shows.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsModel {
    /// One group per module that declares settings.
    pub groups: Vec<SettingsGroup>,
    /// Why settings files are not applied, one line each.
    pub problems: Vec<String>,
    /// The user settings file; `None` when there is none.
    pub user_file: Option<PathBuf>,
    /// The open project's settings file; `None` when no project supplies one.
    pub project_file: Option<PathBuf>,
}

/// What the Settings document's controls ask for.
#[derive(Clone, Debug, PartialEq)]
pub enum SettingsEvent {
    /// Opens the settings file of the user or the project in the editor.
    OpenFile(SettingSource),
}

impl NativeModel for SettingsModel {
    type Event = SettingsEvent;
}

/// Registers the Settings document, its command, menu item, shortcut and
/// renderer.
pub(crate) fn contribute(
    cx: &mut ActivationContext<'_>,
    renderers: &ViewRenderers,
) -> Result<(), ActivationError> {
    let document = Rc::new(SettingsDocument {
        settings: cx.require_service::<Settings>()?,
        modules: cx.require_service::<ModuleDirectory>()?,
    });
    cx.document_factory(DocumentKind::literal(DOCUMENT_SETTINGS), document)?;
    let command = CommandId::literal(COMMAND_SHOW_SETTINGS);
    cx.command(command.clone(), "Settings", |cx| {
        cx.shell
            .open_document(DocumentKind::literal(DOCUMENT_SETTINGS), SETTINGS_RESOURCE);
        Ok(())
    })?;
    cx.menu_item(
        MenuId::literal(MENU_FILE),
        "settings",
        "Settings…",
        command.clone(),
        None,
        900,
    )?;
    // The first shortcut of a command is the one that menus show.
    cx.key_binding("ctrl-,", command.clone(), None)?;
    cx.key_binding("ctrl-alt-p", command, None)?;
    cx.command_keywords(
        &CommandId::literal(COMMAND_SHOW_SETTINGS),
        &["preferences", "options"],
    )?;
    renderers.register(cx, SettingsRenderer)
}

/// Provides the Settings document from the platform's settings.
struct SettingsDocument {
    settings: Rc<Settings>,
    modules: Rc<ModuleDirectory>,
}

impl SettingsDocument {
    fn module_name(&self, entry: &SettingEntry) -> String {
        (self.modules.reports().iter())
            .find(|report| report.manifest.id == entry.owner)
            .map_or_else(
                || entry.owner.to_string(),
                |report| report.manifest.name.clone(),
            )
    }
}

impl DocumentFactory for SettingsDocument {
    fn open(
        &self,
        resource: &str,
        _: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        if resource != SETTINGS_RESOURCE {
            return Err(CommandError::failed(format!(
                "there is no settings document `{resource}`"
            )));
        }
        Ok(OpenedDocument {
            title: "Settings".into(),
            provider: Rc::new(SettingsDocument {
                settings: Rc::clone(&self.settings),
                modules: Rc::clone(&self.modules),
            }),
        })
    }
}

impl NativeProvider for SettingsDocument {
    type Model = SettingsModel;

    fn model(&self, _: &Shell) -> SettingsModel {
        let mut groups: Vec<SettingsGroup> = Vec::new();
        for entry in self.settings.entries() {
            let title = self.module_name(&entry);
            match groups.iter_mut().find(|group| group.title == title) {
                Some(group) => group.entries.push(entry),
                None => groups.push(SettingsGroup {
                    title,
                    entries: vec![entry],
                }),
            }
        }
        SettingsModel {
            groups,
            problems: (self.settings.problems().iter())
                .map(ToString::to_string)
                .collect(),
            user_file: self.settings.file(SettingSource::User),
            project_file: self.settings.file(SettingSource::Project),
        }
    }

    fn handle_native(
        &self,
        event: &SettingsEvent,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let SettingsEvent::OpenFile(source) = event;
        let file = self
            .settings
            .create_file(*source, cx.shell)
            .map_err(CommandError::failed)?;
        cx.shell.open_document(
            DocumentKind::literal(SOURCE_DOCUMENT),
            file.display().to_string(),
        );
        Ok(())
    }
}

/// Draws the Settings document.
struct SettingsRenderer;

impl ViewRenderer for SettingsRenderer {
    type Model = SettingsModel;

    fn controls(&self) -> &'static [&'static str] {
        &["open-user", "open-project", "files", "search"]
    }

    fn render(
        &self,
        model: &SettingsModel,
        context: &mut ViewContext<'_, SettingsEvent>,
    ) -> AnyElement {
        let user = open_button(
            context,
            "open-user",
            "Open User Settings File",
            SettingSource::User,
            model.user_file.is_some(),
            "no user settings file is configured",
        );
        let project = open_button(
            context,
            "open-project",
            "Open Project Settings File",
            SettingSource::Project,
            model.project_file.is_some(),
            "no project is open",
        );
        let shown = |file: &Option<PathBuf>| {
            file.as_ref()
                .map_or_else(|| "none".to_owned(), |file| file.display().to_string())
        };
        let user_file = format!("User file: {}", shown(&model.user_file));
        let project_file = format!("Project file: {}", shown(&model.project_file));
        let files = format!("{user_file} · {project_file}");
        let observer = context.observer();
        let body = context.focus_handle("body");
        let searching = body.contains_focused(context.window, context.app);
        let page = SettingPage::new("All Settings")
            .resettable(false)
            .groups(model.groups.iter().map(|group| group_of(group, &observer)));
        div()
            .size_full()
            .flex()
            .flex_col()
            .text_color(text())
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .p_2()
                    .child(user)
                    .child(project)
                    .child(
                        div()
                            .relative()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .text_color(text_muted())
                            .child(user_file)
                            .child(project_file)
                            .child(context.observe(Control::new("files", Role::Text, files))),
                    ),
            )
            .children(model.problems.iter().enumerate().map(|(index, problem)| {
                div()
                    .relative()
                    .flex_none()
                    .px_2()
                    .text_color(tone(retrowork_platform::Tone::Warning))
                    .child(problem.clone())
                    .child(context.observe(Control::new(
                        format!("problem.{index}"),
                        Role::Text,
                        problem.clone(),
                    )))
            }))
            .child(
                div()
                    .id("settings-body")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .track_focus(&body)
                    .child(
                        SettingsLayout::new("settings")
                            .sidebar_width(px(SIDEBAR_WIDTH))
                            .page(page),
                    )
                    // The search field belongs to the layout, which gives no
                    // access to it, so this records the sidebar header around it.
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .w(px(SIDEBAR_WIDTH))
                            .h(px(SEARCH_HEIGHT))
                            .child(
                                context.observe(
                                    Control::new("search", Role::TextField, "Search settings")
                                        .focused(searching),
                                ),
                            ),
                    ),
            )
            .into_any_element()
    }
}

/// A button that asks for one settings file, disabled with `reason` when
/// there is no such file.
fn open_button(
    context: &mut ViewContext<'_, SettingsEvent>,
    id: &'static str,
    label: &'static str,
    source: SettingSource,
    available: bool,
    reason: &str,
) -> impl IntoElement + use<> {
    let focus = context.focus_handle(id);
    let control = Control::new(id, Role::Button, label)
        .disabled_reason((!available).then(|| reason.to_owned()));
    div()
        .relative()
        .track_focus(&focus)
        .child(Button::new(id).label(label).disabled(!available).on_click(
            context.listener(id, move |_: &ClickEvent| {
                Some(SettingsEvent::OpenFile(source))
            }),
        ))
        .child(context.observe(control))
}

/// The component group of one module's settings.
fn group_of(group: &SettingsGroup, observer: &Observer) -> SettingGroup {
    SettingGroup::new()
        .title(group.title.clone())
        .items(group.entries.iter().map(|entry| item_of(entry, observer)))
}

/// One setting: its key as the title, its description, and its value with
/// the source as the field. The search also matches the value, the source
/// and the module.
fn item_of(entry: &SettingEntry, observer: &Observer) -> SettingItem {
    let mut description = entry.description.clone();
    if entry.user_only {
        description.push_str(" Set it in the user settings file.");
    }
    let mut value = format!("{} ({})", entry.value, entry.source.label());
    let note = match &entry.pending {
        Some(pending) => Some(format!(
            "Restart required: {pending} applies after a restart"
        )),
        None if entry.restart_required => Some("Takes effect after a restart".to_owned()),
        None => None,
    };
    if let Some(note) = &note {
        value.push_str(&format!(" · {note}"));
    }
    let keywords: Vec<SharedString> = vec![
        entry.value.clone().into(),
        entry.source.label().into(),
        entry.owner.to_string().into(),
    ];
    let (key, shown, source) = (entry.key.clone(), entry.value.clone(), entry.source);
    let observer = observer.clone();
    SettingItem::new(
        entry.key.clone(),
        SettingField::render(move |_, _, _| {
            div()
                .relative()
                .flex()
                .flex_col()
                .items_end()
                .child(div().font_family("monospace").child(shown.clone()))
                .child(div().text_color(text_muted()).child(source.label()))
                .children(note.clone().map(|note| {
                    div()
                        .text_color(tone(retrowork_platform::Tone::Warning))
                        .child(note)
                }))
                .child(
                    observer.observe(
                        Control::new(format!("setting.{key}"), Role::Property, key.clone())
                            .value(value.clone()),
                    ),
                )
        }),
    )
    .description(description)
    .keywords(keywords)
}
