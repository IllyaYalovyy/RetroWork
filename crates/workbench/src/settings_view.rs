//! The Settings document: every setting, with a control that changes it.
//!
//! A list beside the settings has their sections, which are the tables of the
//! settings files. The field above it finds settings by their words. A changed
//! value is written into the user's settings file, and applies at once like any
//! other edit of that file. A value from the project's settings file comes
//! before it and is only shown.

use std::{cell::RefCell, path::PathBuf, rc::Rc};

use retrowork_platform::{
    ActivationContext, ActivationError, BarModel, CommandContext, CommandError, CommandId,
    DocumentFactory, DocumentKind, FieldInput, FieldValue, FocusTarget, FormField, FormModel,
    FormSection, InputAction, MenuId, OpenRequest, OpenedDocument, SettingEntry, SettingSource,
    Settings, Shell, TreeModel, TreeNode, ViewContent, ViewEvent, ViewProvider, ViewTarget,
    core::{MENU_FILE, MENU_START},
    document_file::EnsureFile,
    host::Host,
    settings::{DOCUMENT_SETTINGS, SETTINGS_RESOURCE, SHOW_SECTION},
};
use toml::Value;

/// Opens the Settings document (File > Settings…, Ctrl+, or Ctrl+Alt+P).
pub const COMMAND_SHOW_SETTINGS: &str = "workbench.show-settings";
/// The Editor module's document kind for a file; settings files open as one.
const SOURCE_DOCUMENT: &str = "projects.source";
/// The field that finds settings, and the event that asks for the keyboard there.
const SEARCH: &str = "search";
/// The row that stands for all sections.
const ALL: &str = "all";
/// The buttons that open a settings file.
const OPEN_USER: &str = "open-user";
const OPEN_PROJECT: &str = "open-project";
/// Words that start with a small letter within a name.
const SMALL_WORDS: [&str; 6] = ["at", "by", "in", "of", "on", "to"];

/// Registers the Settings document, its command, menu item and shortcuts.
pub(crate) fn contribute(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    let settings = cx.require_service::<Settings>()?;
    let kind = DocumentKind::literal(DOCUMENT_SETTINGS);
    cx.document_factory(kind, Rc::new(SettingsDocument(settings)))?;
    let command = CommandId::literal(COMMAND_SHOW_SETTINGS);
    cx.command(command.clone(), "Settings", |cx| {
        let kind = DocumentKind::literal(DOCUMENT_SETTINGS);
        let search = ViewEvent::InputAction {
            action: SEARCH.into(),
            text: String::new(),
        };
        (cx.shell).open_document_with_event(kind, SETTINGS_RESOURCE, search);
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
    let start = MenuId::literal(MENU_START);
    cx.menu_item(start, "settings", "Settings…", command.clone(), None, 201)?;
    // The first shortcut of a command is the one that menus show.
    cx.key_binding("ctrl-,", command.clone(), None)?;
    cx.key_binding("ctrl-alt-p", command.clone(), None)?;
    cx.command_keywords(&command, &["preferences", "options"])
}

/// Opens the Settings document.
struct SettingsDocument(Rc<Settings>);

impl DocumentFactory for SettingsDocument {
    fn open(
        &self,
        request: &OpenRequest<'_>,
        _: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        let resource = request.resource;
        if resource != SETTINGS_RESOURCE {
            return Err(CommandError::failed(format!(
                "there is no settings document `{resource}`"
            )));
        }
        Ok(OpenedDocument {
            title: "Settings".into(),
            provider: Rc::new(SettingsPage::new(Rc::clone(&self.0))),
        })
    }
}

/// The settings that the user looks at.
struct SettingsPage {
    settings: Rc<Settings>,
    /// The section that is shown, or all of them.
    section: RefCell<Option<String>>,
    /// Words that the shown settings have.
    query: RefCell<String>,
}

impl SettingsPage {
    fn new(settings: Rc<Settings>) -> Self {
        Self {
            settings,
            section: RefCell::default(),
            query: RefCell::default(),
        }
    }

    /// The settings with the words that the user typed, by section.
    fn found(&self) -> Vec<(String, Vec<SettingEntry>)> {
        let query = self.query.borrow().to_lowercase();
        let mut sections: Vec<(String, Vec<SettingEntry>)> = Vec::new();
        for entry in self.settings.entries() {
            if !has_words(&entry, &query) {
                continue;
            }
            let section = entry.key.split('.').next().unwrap_or_default().to_owned();
            match sections.last_mut() {
                Some((last, entries)) if *last == section => entries.push(entry),
                _ => sections.push((section, vec![entry])),
            }
        }
        sections
    }

    /// The control of a setting. It shows the value that the settings files have,
    /// also when that applies only after a restart.
    fn field(&self, entry: &SettingEntry) -> FormField {
        let value = entry.pending.as_ref().unwrap_or(&entry.value);
        let mut detail = entry.description.clone();
        let mut add = |note: &str| detail = format!("{detail} {note}");
        if entry.pending.is_some() {
            add("The new value applies after a restart.");
        } else if entry.restart_required {
            add("A change applies after a restart.");
        }
        let by_project = entry.source == SettingSource::Project;
        if by_project {
            add("The settings file of this project sets it.");
        }
        let shown = match value {
            _ if by_project => FieldValue::Fixed(in_words(entry, value)),
            _ if !entry.options.is_empty() => FieldValue::OneOf {
                options: (entry.options.iter())
                    .map(|(_, name)| name.clone())
                    .collect(),
                chosen: (entry.options.iter()).position(|(option, _)| option == value),
                otherwise: value.to_string(),
            },
            Value::Boolean(on) => FieldValue::Switch(*on),
            Value::Array(items) if !self.takes_words(entry) => {
                FieldValue::Fixed(match items.len() {
                    0 => "None".into(),
                    1 => "1 entry".into(),
                    count => format!("{count} entries"),
                })
            }
            value => FieldValue::text(in_words(entry, value), ""),
        };
        let name = entry.key.split_once('.').map_or("", |(_, name)| name);
        let field = FormField::new(&entry.key, title(name), shown).with_detail(detail);
        // What cannot be changed here cannot be lost here either.
        if !entry.set_by_user || matches!(field.value, FieldValue::Fixed(_)) {
            return field;
        }
        field.with_reset(match in_words(entry, &entry.default) {
            default if default.is_empty() => "Reset".to_owned(),
            default => format!("Reset to {default}"),
        })
    }

    /// Whether the setting is a list of words, and not of anything that has parts.
    fn takes_words(&self, entry: &SettingEntry) -> bool {
        let words = Value::Array(vec!["word".into()]);
        self.settings.check(&entry.key, &words).is_ok()
    }

    /// Writes what the user made of the control of the setting `key`.
    fn change(&self, key: &str, input: FieldInput, shell: &mut Shell) -> Result<(), String> {
        let entries = self.settings.entries();
        let entry = (entries.into_iter()).find(|entry| entry.key == key);
        let entry = entry.ok_or("this setting does not exist any more")?;
        let value = match input {
            FieldInput::Default => return self.settings.reset_user(key, shell),
            FieldInput::Switch(on) => Value::Boolean(on),
            FieldInput::Option(index) => {
                let option = entry.options.into_iter().nth(index);
                option.ok_or("this value cannot be chosen any more")?.0
            }
            FieldInput::Text(text) => typed(&entry.default, &text)?,
        };
        self.settings.set_user(key, &value, shell)
    }

    fn open_file(&self, source: SettingSource, host: &Host) -> Result<(), String> {
        let file = self.settings.file(source);
        let file = file.ok_or("There is no such settings file any more")?;
        open_config_file(host, file, self.settings.template(source));
        Ok(())
    }
}

/// Opens a configuration file in an editor. A missing one is made with `text`.
pub(crate) fn open_config_file(host: &Host, path: PathBuf, text: String) {
    let file = path.display().to_string();
    let opened = move |made, cx: &mut CommandContext<'_>| match made {
        Ok(()) => {
            let kind = DocumentKind::literal(SOURCE_DOCUMENT);
            cx.shell.open_document(kind, file);
            cx.shell.request_focus(FocusTarget::DocumentEditor);
        }
        Err(reason) => {
            (cx.shell).report_failure(format!("Cannot create {file}: {reason}"));
        }
    };
    host.ask(EnsureFile { path, text }, opened).detach();
}

impl ViewProvider for SettingsPage {
    fn content(&self, _: &Shell) -> ViewContent {
        let sections = self.found();
        let is_searching = !self.query.borrow().trim().is_empty();
        let chosen = (self.section.borrow().clone())
            .filter(|chosen| sections.iter().any(|(section, _)| section == chosen));
        let row = |id: &str, label: String, count: usize| {
            let row = TreeNode::leaf(id, label);
            if is_searching {
                row.with_detail(count.to_string())
            } else {
                row
            }
        };
        let count = sections.iter().map(|(_, entries)| entries.len()).sum();
        let rows = std::iter::once(row(ALL, "All Settings".into(), count))
            .chain((sections.iter()).map(|(id, entries)| row(id, title(id), entries.len())));
        let search = FieldValue::text(self.query.borrow().clone(), "Find a setting");
        let tree = TreeModel {
            roots: rows.filter(|_| !sections.is_empty()).collect(),
            selected: Some(chosen.clone().unwrap_or_else(|| ALL.into())),
            bar: Some(BarModel {
                fields: vec![FormField::new(SEARCH, "Find a setting", search).with_icon("search")],
                ..BarModel::default()
            }),
            empty_hint: "No setting has these words.".into(),
            ..TreeModel::default()
        };
        let problems = self.settings.problems();
        let problems: Vec<_> = problems.iter().map(ToString::to_string).collect();
        let button = |id, label: &str| InputAction {
            id,
            label: label.into(),
            enabled: true,
        };
        let mut actions = Vec::new();
        let user = self.settings.file(SettingSource::User);
        if user.is_some() {
            actions.push(button(OPEN_USER, "Open Settings File"));
        }
        if self.settings.file(SettingSource::Project).is_some() {
            actions.push(button(OPEN_PROJECT, "Open the Project's File"));
        }
        let form = FormModel {
            title: chosen.as_deref().map_or("All Settings".into(), title),
            detail: user.map(|file| format!("Your values are kept in {}.", file.display())),
            problem: (!problems.is_empty()).then(|| problems.join("\n")),
            sections: (sections.iter())
                .filter(|(id, _)| chosen.as_ref().is_none_or(|chosen| chosen == id))
                .map(|(id, entries)| FormSection {
                    title: chosen.is_none().then(|| title(id)),
                    fields: entries.iter().map(|entry| self.field(entry)).collect(),
                })
                .collect(),
            actions,
        };
        ViewContent::TreeForm(tree, form)
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::FieldChanged(field, FieldInput::Text(text)) if field == SEARCH => {
                self.query.replace(text);
                self.section.replace(None);
                Ok(())
            }
            ViewEvent::FieldChanged(key, input) => self.change(&key, input, cx.shell),
            ViewEvent::TreeSelect(row) | ViewEvent::TreeActivate(row) => {
                self.section.replace((row != ALL).then_some(row));
                Ok(())
            }
            ViewEvent::InputAction { action, text } => match action.as_str() {
                SHOW_SECTION => {
                    self.query.take();
                    self.section.replace(Some(text));
                    Ok(())
                }
                OPEN_USER => self.open_file(SettingSource::User, &cx.services.own_host()),
                OPEN_PROJECT => self.open_file(SettingSource::Project, &cx.services.host()),
                _ => {
                    if let Some(page) = cx.shell.active_document().map(|document| document.id) {
                        (cx.shell).request_field(ViewTarget::Document(page), SEARCH);
                    }
                    Ok(())
                }
            },
            _ => Ok(()),
        }
        .map_err(CommandError::Failed)
    }
}

/// Whether `entry` has all words of `query`, which is in lowercase.
fn has_words(entry: &SettingEntry, query: &str) -> bool {
    let mut text = format!("{} {}", entry.key, entry.description);
    for (_, name) in &entry.options {
        text = format!("{text} {name}");
    }
    let text = text.to_lowercase();
    query.split_whitespace().all(|word| text.contains(word))
}

/// The part `id` of a key as a title: `format-on-save` is `Format on Save`.
fn title(id: &str) -> String {
    let words = id.split('-').enumerate().map(|(index, word)| {
        let mut letters = word.chars();
        match letters.next() {
            Some(first) if index == 0 || !SMALL_WORDS.contains(&word) => {
                first.to_uppercase().chain(letters).collect()
            }
            _ => word.to_owned(),
        }
    });
    words.collect::<Vec<_>>().join(" ")
}

/// A value of `entry` as the user reads and types it.
fn in_words(entry: &SettingEntry, value: &Value) -> String {
    let option = entry.options.iter().find(|(option, _)| option == value);
    match value {
        _ if option.is_some() => option.map(|(_, name)| name.clone()).unwrap_or_default(),
        Value::Boolean(true) => "On".into(),
        Value::Boolean(false) => "Off".into(),
        Value::String(text) => text.clone(),
        Value::Float(number) => number.to_string(),
        Value::Array(items) => {
            shlex::try_join(items.iter().filter_map(Value::as_str)).unwrap_or_default()
        }
        value => value.to_string(),
    }
}

/// What the user typed as a value of the same type as `like`.
fn typed(like: &Value, text: &str) -> Result<Value, String> {
    let trimmed = text.trim();
    match like {
        Value::Integer(_) => (trimmed.parse().map(Value::Integer))
            .map_err(|_| "Type a whole number, such as 12.".into()),
        Value::Float(_) => (trimmed.parse().map(Value::Float))
            .map_err(|_| "Type a number, such as 12 or 12.5.".into()),
        Value::Array(_) => {
            let words = shlex::split(text).ok_or("A quotation mark has no other one.")?;
            Ok(Value::Array(words.into_iter().map(Value::String).collect()))
        }
        _ => Ok(Value::String(text.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        time::{Duration, Instant},
    };

    use retrowork_platform::{
        Module, ModuleManifest, PLATFORM_API_VERSION, Platform, SettingDefinition,
    };

    use super::*;

    /// Registers the page and a setting of each kind.
    struct Sample;

    impl Module for Sample {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("sample", "Sample", PLATFORM_API_VERSION)
        }

        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            contribute(cx)?;
            let positive = |size: &f64| (*size > 0.).then_some(()).ok_or("too small".into());
            cx.setting(SettingDefinition::new("text.size", 13., "Pixels.").check(positive))?;
            cx.setting(SettingDefinition::new(
                "text.wrap-at-end",
                true,
                "Long lines.",
            ))?;
            let order = SettingDefinition::new("text.order", "a".to_owned(), "Of the list.");
            cx.setting(order.one_of([("a".into(), "By Name"), ("b".into(), "By Size")]))?;
            let count = SettingDefinition::new("tool.count", 4, "How many.");
            cx.setting(count.restart_required())?;
            let words = Vec::<String>::new();
            cx.setting(SettingDefinition::new("tool.words", words, "To say."))?;
            let parts = Vec::<toml::Table>::new();
            cx.setting(SettingDefinition::new("tool.parts", parts, "Its parts."))?;
            Ok(())
        }
    }

    /// The page of an application whose user has the settings file `text`.
    struct Fixture {
        folder: tempfile::TempDir,
        platform: Platform,
    }

    impl Fixture {
        fn new(text: &str) -> Self {
            let folder = tempfile::tempdir().unwrap();
            let file = folder.path().join("settings.toml");
            fs::write(&file, text).unwrap();
            let builder = Platform::builder().user_settings(&file).module(Sample);
            let mut platform = builder.build();
            platform
                .execute(&CommandId::literal(COMMAND_SHOW_SETTINGS), None)
                .unwrap();
            Self { folder, platform }
        }

        fn file(&self) -> PathBuf {
            self.folder.path().join("settings.toml")
        }

        fn page(&self) -> ViewTarget {
            ViewTarget::Document(self.platform.shell().active_document().unwrap().id)
        }

        /// The labels of the rows, the title of the form, and its fields with
        /// their values and resets.
        fn shown(&self) -> (Vec<String>, String, Vec<String>) {
            let ViewTarget::Document(page) = self.page() else {
                unreachable!("the page is a document");
            };
            let Some(ViewContent::TreeForm(tree, form)) = self.platform.document_content(page)
            else {
                panic!("not a form");
            };
            let rows = (tree.roots.iter()).map(|row| match &row.detail {
                Some(count) => format!("{} {count}", row.label),
                None => row.label.clone(),
            });
            let fields = (form.sections.iter().flat_map(|section| &section.fields))
                .filter(|field| !field.id.starts_with("workbench."));
            let fields = fields.map(|field| {
                let value = match &field.value {
                    FieldValue::Text { text, .. } => text.clone(),
                    FieldValue::OneOf {
                        options, chosen, ..
                    } => format!("{} of {options:?}", options[chosen.unwrap()]),
                    FieldValue::Switch(on) => on.to_string(),
                    FieldValue::Fixed(text) => format!("fixed {text}"),
                    FieldValue::AnyOf(_) => unreachable!("no setting has check boxes"),
                };
                let reset = field.reset.as_deref().map(|name| format!(" ({name})"));
                format!("{}: {value}{}", field.label, reset.unwrap_or_default())
            });
            (rows.collect(), form.title.clone(), fields.collect())
        }

        fn change(&mut self, field: &str, input: FieldInput) -> Result<(), String> {
            let page = self.page();
            (self.platform)
                .form_event(&page, ViewEvent::FieldChanged(field.into(), input))
                .map_err(|error| error.to_string())
        }

        /// Waits until the user's file has such a text.
        fn expect_written(&mut self, is_it: impl Fn(&str) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let text = fs::read_to_string(self.file()).unwrap();
                if is_it(&text) {
                    break;
                }
                assert!(Instant::now() < deadline, "{text}");
                self.platform.wait(Duration::from_millis(20));
                self.platform.pump();
            }
        }
    }

    #[test]
    fn every_kind_of_setting_has_its_control() {
        let fixture = Fixture::new(
            "[text]\nsize = 14.5\norder = \"b\"\n[tool]\nwords = [\"a b\", \"c\"]\nparts = [{ x = 1 }]\n",
        );
        let (rows, title, fields) = fixture.shown();
        assert_eq!(rows, ["All Settings", "Workbench", "Text", "Tool"]);
        assert_eq!(title, "All Settings");
        assert_eq!(
            fields,
            [
                "Size: 14.5 (Reset to 13)",
                "Wrap at End: true",
                "Order: By Size of [\"By Name\", \"By Size\"] (Reset to By Name)",
                "Count: 4",
                "Words: 'a b' c (Reset)",
                "Parts: fixed 1 entry",
            ]
        );
    }

    #[test]
    fn words_and_sections_choose_the_settings() {
        let mut fixture = Fixture::new("");
        let page = fixture.page();
        (fixture.platform)
            .view_event(&page, ViewEvent::TreeSelect("tool".into()))
            .unwrap();
        assert_eq!(fixture.shown().1, "Tool");
        assert_eq!(fixture.shown().2.len(), 3);
        // New words look everywhere, also in the names of the options.
        let words = FieldInput::Text("by name".into());
        fixture.change(SEARCH, words).unwrap();
        let (rows, title, fields) = fixture.shown();
        assert_eq!(rows, ["All Settings 1", "Text 1"]);
        assert_eq!(title, "All Settings");
        assert_eq!(fields.len(), 1);
        fixture
            .change(SEARCH, FieldInput::Text("no such words".into()))
            .unwrap();
        assert_eq!(fixture.shown().0, Vec::<String>::new());
    }

    #[test]
    fn changes_are_written_into_the_users_file() {
        let mut fixture = Fixture::new("# Mine.\n[text]\n# Big.\nsize = 14 # px\n");
        let text = |text: &str| FieldInput::Text(text.into());
        fixture.change("text.size", text(" 15.5 ")).unwrap();
        fixture.change("text.order", FieldInput::Option(1)).unwrap();
        fixture
            .change("text.wrap-at-end", FieldInput::Switch(false))
            .unwrap();
        fixture.change("tool.count", text("5")).unwrap();
        fixture.change("tool.words", text("x 'y z'")).unwrap();
        let written = "# Mine.\n[text]\n# Big.\nsize = 15.5 # px\norder = \"b\"\n\
                       wrap-at-end = false\n\n[tool]\ncount = 5\nwords = [\"x\", \"y z\"]\n";
        fixture.expect_written(|text| text == written);
        // This one waits for a restart, and the control shows it already.
        assert_eq!(fixture.shown().2[3], "Count: 5 (Reset to 4)");

        for (field, input, reason) in [
            ("text.size", "big", "Type a number"),
            ("text.size", "0", "too small"),
            ("tool.count", "1.5", "Type a whole number"),
            ("tool.words", "'x", "quotation mark"),
        ] {
            let refused = fixture.change(field, text(input)).unwrap_err();
            assert!(refused.contains(reason), "{field}: {refused}");
        }
        fixture.change("text.size", FieldInput::Default).unwrap();
        assert_eq!(fixture.shown().2[0], "Size: 13");
        fixture.expect_written(|text| text.starts_with("# Mine.\n[text]\n# Big.\norder"));
    }
}
