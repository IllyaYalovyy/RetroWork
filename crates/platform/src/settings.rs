//! Typed settings that modules register and people edit in TOML files.
//!
//! A module registers each setting with [`ActivationContext::setting`]: a key
//! such as `file-finder.result-limit`, a typed default and a description. The
//! value in effect comes from, in increasing precedence:
//!
//! 1. the default,
//! 2. the user settings file given to [`crate::PlatformBuilder::user_settings`],
//! 3. the project settings file, `.retrowork/settings.toml` in the folder set
//!    with [`Settings::set_project`].
//!
//! A key is written as `name = value` inside its `[section]` table, so
//! `file-finder.result-limit` is `result-limit` in `[file-finder]`.
//!
//! Each file is checked as a whole. An unknown key, a value of the wrong
//! type, a value the setting refuses, a syntax error or an unreadable file
//! rejects every value of that file: the values it had at its last valid read
//! stay in effect, and each problem is reported with the file, the key and the
//! reason. Start-up never fails because of a settings file.
//!
//! The user file is read once all modules are active, so a setting has its default
//! while modules activate. The project file is read when its project opens, and its
//! values count as soon as they are there. Both are read again after every change.
//! A setting registered as needing a restart keeps the value it had at start-up,
//! and a later value is reported as pending. Such a setting can be set only in the
//! user file, because start-up comes before any project opens.
//!
//! Settings files are configuration a person writes. Machine-local state, such
//! as open documents or the configuration a project last used, stays in the
//! state files, and no setting is meant to hold a secret.
//!
//! [`ActivationContext::setting`]: crate::ActivationContext::setting

use std::{
    cell::RefCell,
    collections::BTreeMap,
    fmt,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_host::files::Files;
use serde::{Serialize, de::DeserializeOwned};

use crate::{
    CommandContext,
    config_files::{ConfigFiles, Text, TextsAt},
    guard::ModuleGuard,
    host::Host,
    id::{DocumentKind, ModuleId},
    model::ViewEvent,
    services::ModuleResource,
    shell::Shell,
    text::Tone,
};

/// Where a project keeps its settings, relative to the project folder.
pub const PROJECT_SETTINGS_FILE: &str = ".retrowork/settings.toml";

/// The most values that a new file names for a setting that allows others, too.
const MAX_EXAMPLES: usize = 5;

/// Where the value in effect came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SettingSource {
    /// The built-in default.
    Default,
    /// The user's settings file.
    User,
    /// The project's settings file.
    Project,
}

impl SettingSource {
    /// Text for people, e.g. `user file`.
    pub fn label(self) -> &'static str {
        match self {
            SettingSource::Default => "default",
            SettingSource::User => "user file",
            SettingSource::Project => "project file",
        }
    }
}

/// A setting a module registers: its key, typed default and documentation.
pub struct SettingDefinition<T> {
    key: String,
    default: T,
    description: String,
    options: Vec<(T, &'static str)>,
    offers: Option<Offers<T>>,
    restart_required: bool,
    user_only: bool,
    check: Option<Check<T>>,
    replaced: Option<Replaced<T>>,
}

/// Lists values to choose from, each with its name.
type Offers<T> = Box<dyn Fn() -> Vec<(T, String)>>;

/// Refuses a typed value with the reason.
type Check<T> = Box<dyn Fn(&T) -> Result<(), String>>;

/// The key of an earlier setting, and what its value stands for now.
type Replaced<T> = (&'static str, fn(&toml::Value) -> Option<T>);

impl<T> SettingDefinition<T> {
    /// A setting under `key`, which must be `section.name` in lowercase
    /// letters, digits and hyphens. `description` says what it controls.
    pub fn new(key: &str, default: T, description: &str) -> Self {
        Self {
            key: key.to_owned(),
            default,
            description: description.to_owned(),
            options: Vec::new(),
            offers: None,
            restart_required: false,
            user_only: false,
            check: None,
            replaced: None,
        }
    }

    /// Lets the user choose among these values, each with a name for people.
    /// Any other value is refused.
    pub fn one_of(mut self, options: impl IntoIterator<Item = (T, &'static str)>) -> Self {
        self.options = options.into_iter().collect();
        self
    }

    /// Lets the user choose among the values that `list` returns whenever the
    /// setting is shown, each with a name for people. Other values are allowed,
    /// too.
    pub fn offers(mut self, list: impl Fn() -> Vec<(T, String)> + 'static) -> Self {
        self.offers = Some(Box::new(list));
        self
    }

    /// The setting is read only at start-up, so a change takes effect after
    /// a restart. Start-up comes before any project opens, so such a setting
    /// can be set only in the user settings file.
    pub fn restart_required(mut self) -> Self {
        self.restart_required = true;
        self
    }

    /// The setting depends on the person or machine, not on the project, so a
    /// project settings file may not set it.
    pub fn user_only(mut self) -> Self {
        self.user_only = true;
        self
    }

    /// Refuses values that have the right type but are not acceptable, with
    /// the reason. The default must pass.
    pub fn check(mut self, check: impl Fn(&T) -> Result<(), String> + 'static) -> Self {
        self.check = Some(Box::new(check));
        self
    }

    /// Takes the place of the setting that had the key `former`. A file that still has
    /// that one counts as if it had what `read` makes of its value, until the user
    /// changes this setting.
    pub fn replaces(mut self, former: &'static str, read: fn(&toml::Value) -> Option<T>) -> Self {
        self.replaced = Some((former, read));
        self
    }

    /// Has `guard` call the code in it. Without that code all values may do.
    pub(crate) fn guarded(mut self, guard: &ModuleGuard) -> Self
    where
        T: 'static,
    {
        self.offers = self.offers.map(|list| -> Offers<T> {
            let guard = guard.clone();
            Box::new(move || guard.call(&list).unwrap_or_default())
        });
        self.check = self.check.map(|check| -> Check<T> {
            let guard = guard.clone();
            Box::new(move |value| guard.call(|| check(value)).unwrap_or(Ok(())))
        });
        self
    }
}

/// A registered setting. [`Setting::get`] returns the typed value in effect.
#[derive(Clone)]
pub struct Setting<T> {
    key: Rc<str>,
    default: T,
    settings: Rc<Settings>,
}

impl<T: Clone + DeserializeOwned> Setting<T> {
    /// The setting's key.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The value in effect: the default until the files are read, and the
    /// start-up value for a setting that needs a restart.
    pub fn get(&self) -> T {
        self.settings
            .value(&self.key)
            .and_then(|value| value.try_into().ok())
            .unwrap_or_else(|| self.default.clone())
    }
}

/// One registered setting as people see it.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingEntry {
    /// The setting's name, as written in the settings files.
    pub key: String,
    /// The module that registered it.
    pub owner: ModuleId,
    /// What the setting does.
    pub description: String,
    /// The values to choose from with their names. Without any, every value of the
    /// right type may do.
    pub options: Vec<(toml::Value, String)>,
    /// The value without a settings file.
    pub default: toml::Value,
    /// The value in effect.
    pub value: toml::Value,
    /// Which file the value in effect came from.
    pub source: SettingSource,
    /// Whether the user's settings file has a value.
    pub set_by_user: bool,
    /// Whether a change takes effect only after a restart.
    pub restart_required: bool,
    /// Whether only the user's settings file may set it, not a project's.
    pub user_only: bool,
    /// A value read after start-up that takes effect after a restart.
    pub pending: Option<toml::Value>,
}

/// Why a settings file was not applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingProblem {
    /// The settings file.
    pub file: PathBuf,
    /// The key the problem is about; `None` for the file as a whole.
    pub key: Option<String>,
    /// What was wrong with the file or the key.
    pub reason: String,
}

impl fmt::Display for SettingProblem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.key {
            Some(key) => write!(formatter, "{}: {key}: {}", self.file.display(), self.reason),
            None => write!(formatter, "{}: {}", self.file.display(), self.reason),
        }
    }
}

type Validate = Rc<dyn Fn(&toml::Value) -> Result<(), String>>;
type Options = Rc<dyn Fn() -> Vec<(toml::Value, String)>>;
type ReadFormer = Rc<dyn Fn(&toml::Value) -> Option<toml::Value>>;

/// What the platform keeps of a registered setting.
struct Definition {
    owner: ModuleId,
    /// Counts the registrations.
    place: usize,
    description: String,
    options: Options,
    /// Whether values that are no option are allowed, too.
    is_open: bool,
    default: toml::Value,
    restart_required: bool,
    user_only: bool,
    validate: Validate,
    /// The key of the setting that this one replaces, and how its value is read.
    replaced: Option<(&'static str, ReadFormer)>,
}

/// One settings file and the values of its last valid read.
#[derive(Default)]
struct Layer {
    file: Option<PathBuf>,
    values: BTreeMap<String, toml::Value>,
    problems: Vec<SettingProblem>,
}

#[derive(Default)]
struct Inner {
    definitions: BTreeMap<String, Definition>,
    /// How many settings were registered so far.
    registered: usize,
    user: Layer,
    project: Layer,
    /// Set at start-up: the values of settings that need a restart.
    started: Option<BTreeMap<String, (toml::Value, SettingSource)>>,
    revision: u64,
}

impl Inner {
    fn layer(&self, source: SettingSource) -> Option<&Layer> {
        match source {
            SettingSource::Default => None,
            SettingSource::User => Some(&self.user),
            SettingSource::Project => Some(&self.project),
        }
    }

    fn layer_mut(&mut self, source: SettingSource) -> Option<&mut Layer> {
        match source {
            SettingSource::Default => None,
            SettingSource::User => Some(&mut self.user),
            SettingSource::Project => Some(&mut self.project),
        }
    }

    /// The settings in the order in which the modules registered them, those of a
    /// section together.
    fn in_order(&self) -> Vec<(&String, &Definition)> {
        let section = |key: &String| key.split('.').next().unwrap_or_default().to_owned();
        let mut settings: Vec<_> = self.definitions.iter().collect();
        settings.sort_by_key(|(_, definition)| definition.place);
        let mut sections = Vec::new();
        for (key, _) in &settings {
            let section = section(key);
            if !sections.contains(&section) {
                sections.push(section);
            }
        }
        settings.sort_by_key(|(key, _)| sections.iter().position(|it| *it == section(key)));
        settings
    }

    /// The newest valid value of `key` and its source, ignoring restarts.
    fn current(&self, key: &str) -> Option<(toml::Value, SettingSource)> {
        let definition = self.definitions.get(key)?;
        [
            (&self.project, SettingSource::Project),
            (&self.user, SettingSource::User),
        ]
        .into_iter()
        .find_map(|(layer, source)| Some((layer.values.get(key)?.clone(), source)))
        .or_else(|| Some((definition.default.clone(), SettingSource::Default)))
    }

    /// The value in effect and its source.
    fn effective(&self, key: &str) -> Option<(toml::Value, SettingSource)> {
        match self.started.as_ref().and_then(|started| started.get(key)) {
            Some(started) => Some(started.clone()),
            None => self.current(key),
        }
    }

    /// The setting that takes the place of the one with the key `former`, and what
    /// `value` of that stands for.
    fn replacing(&self, former: &str, value: &toml::Value) -> Option<(String, toml::Value)> {
        self.definitions.iter().find_map(|(key, definition)| {
            let (replaced, read) = definition.replaced.as_ref()?;
            let value = (*replaced == former).then(|| read(value))??;
            Some((key.clone(), value))
        })
    }

    /// Checks every value of a parsed file. Either all are accepted or none.
    fn validate(
        &self,
        file: &Path,
        source: SettingSource,
        table: toml::Table,
    ) -> Result<BTreeMap<String, toml::Value>, Vec<SettingProblem>> {
        let mut values = BTreeMap::new();
        let mut former = Vec::new();
        let mut problems = Vec::new();
        let mut problem = |key: String, reason: String| {
            problems.push(SettingProblem {
                file: file.to_owned(),
                key: Some(key),
                reason,
            });
        };
        for (section, entries) in table {
            let toml::Value::Table(entries) = entries else {
                problem(
                    section,
                    "unknown setting; write settings as `name = value` inside their `[section]` table"
                        .into(),
                );
                continue;
            };
            for (name, value) in entries {
                let mut key = format!("{section}.{name}");
                let mut value = value;
                let replacing = self.replacing(&key, &value);
                let is_former = replacing.is_some();
                if let Some(replacing) = replacing {
                    (key, value) = replacing;
                }
                match self.definitions.get(&key) {
                    None => problem(key, "unknown setting".into()),
                    Some(definition)
                        if definition.user_only && source == SettingSource::Project =>
                    {
                        let reason = if definition.restart_required {
                            "needs a restart and is read before a project opens, so it can be set only in the user settings file"
                        } else {
                            "can be set only in the user settings file"
                        };
                        problem(key, reason.into());
                    }
                    Some(definition) => match (definition.validate)(&value) {
                        Ok(()) if is_former => former.push((key, value)),
                        Ok(()) => {
                            values.insert(key, value);
                        }
                        Err(reason) => problem(key, reason),
                    },
                }
            }
        }
        // A file can have both. Then the new one counts.
        for (key, value) in former {
            values.entry(key).or_insert(value);
        }
        if problems.is_empty() {
            Ok(values)
        } else {
            Err(problems)
        }
    }
}

/// The registered settings and the files they are read from. The platform
/// offers it as a core service, so every module can use it.
pub struct Settings {
    inner: RefCell<Inner>,
    /// The user's file, and those that modules have beside it.
    user_files: Rc<ConfigFiles>,
    /// The file of the project.
    project_files: RefCell<Rc<ConfigFiles>>,
    /// Reaches the files of projects, once the settings have started.
    project_host: RefCell<Option<Host>>,
}

/// Document kind of the Settings document, which the front end provides.
pub const DOCUMENT_SETTINGS: &str = "workbench.settings";
/// The only resource of the Settings document.
pub const SETTINGS_RESOURCE: &str = "all";
/// The [`ViewEvent::InputAction`] that has the Settings document show the section in its
/// text, which is the part of the keys before the dot.
pub const SHOW_SECTION: &str = "show-section";

/// Opens the Settings document with one `section` of the settings, such as `editor`.
pub fn show_section(section: &str, shell: &mut Shell) {
    let event = ViewEvent::InputAction {
        action: SHOW_SECTION.into(),
        text: section.into(),
    };
    let kind = DocumentKind::literal(DOCUMENT_SETTINGS);
    shell.open_document_with_event(kind, SETTINGS_RESOURCE, event);
}

impl Settings {
    /// Settings read from `user_file` and, once a project is set, from its
    /// project file. `None` reads no user file.
    pub(crate) fn new(user_file: Option<PathBuf>) -> Self {
        let user_file = user_file.map(|file| std::path::absolute(&file).unwrap_or(file));
        Self {
            inner: RefCell::new(Inner {
                user: Layer {
                    file: user_file,
                    ..Layer::default()
                },
                ..Inner::default()
            }),
            user_files: Rc::default(),
            project_files: RefCell::default(),
            project_host: RefCell::default(),
        }
    }

    /// Checks a definition and turns it into what is kept and the handle that
    /// reads it.
    pub(crate) fn prepare<T>(
        self: &Rc<Self>,
        owner: &ModuleId,
        definition: SettingDefinition<T>,
    ) -> Result<(String, impl FnOnce() + 'static, Setting<T>), String>
    where
        T: Clone + Serialize + DeserializeOwned + 'static,
    {
        let SettingDefinition {
            key,
            default,
            description,
            options,
            offers,
            restart_required,
            user_only,
            check,
            replaced,
        } = definition;
        check_key(&key)?;
        if self.inner.borrow().definitions.contains_key(&key) {
            return Err(format!("setting `{key}` is already registered"));
        }
        if description.trim().is_empty() {
            return Err(format!("setting `{key}` has no description"));
        }
        let in_toml = |what: &str, value: &T| {
            toml::Value::try_from(value)
                .map_err(|error| format!("{what} of setting `{key}` is not a TOML value: {error}"))
        };
        let default_value = in_toml("default", &default)?;
        let options = (options.iter())
            .map(|(value, name)| Ok((in_toml("an option", value)?, (*name).to_owned())))
            .collect::<Result<Vec<_>, String>>()?;
        let allowed = options.clone();
        let is_open = offers.is_some();
        let options: Options = match offers {
            Some(offers) => Rc::new(move || {
                let written = |(value, name)| Some((toml::Value::try_from(value).ok()?, name));
                offers().into_iter().filter_map(written).collect()
            }),
            None => Rc::new(move || options.clone()),
        };
        let validate: Validate = Rc::new(move |value: &toml::Value| {
            let typed: T = value
                .clone()
                .try_into()
                .map_err(|error: toml::de::Error| error.message().to_owned())?;
            if !allowed.is_empty() && allowed.iter().all(|(option, _)| option != value) {
                return Err(format!("must be one of {}", listed(&allowed)));
            }
            check.as_ref().map_or(Ok(()), |check| check(&typed))
        });
        validate(&default_value)
            .map_err(|reason| format!("default of setting `{key}` is refused: {reason}"))?;
        let replaced = replaced.map(|(former, read)| {
            let read: ReadFormer = Rc::new(move |value| toml::Value::try_from(read(value)?).ok());
            (former, read)
        });
        let mut stored = Definition {
            owner: owner.clone(),
            place: 0,
            description,
            options,
            is_open,
            default: default_value,
            restart_required,
            // Values are fixed at start-up, before a project file is read.
            user_only: user_only || restart_required,
            validate,
            replaced,
        };
        let settings = Rc::clone(self);
        let staged_key = key.clone();
        let commit = move || {
            let mut inner = settings.inner.borrow_mut();
            stored.place = inner.registered;
            inner.registered += 1;
            inner.definitions.insert(staged_key, stored);
        };
        let handle = Setting {
            key: key.as_str().into(),
            default,
            settings: Rc::clone(self),
        };
        Ok((key, commit, handle))
    }

    /// Removes a registration when its module stops.
    pub(crate) fn remove(&self, key: &str) {
        self.inner.borrow_mut().definitions.remove(key);
    }

    /// Reads the user file from `files` once every module is active, and fixes the
    /// values of settings that need a restart from that. The files are followed from
    /// then on, those of the user by `own` and that of a project by `project`.
    pub(crate) fn start(&self, files: &Files, own: &Host, project: Host, shell: &mut Shell) {
        if let Some(file) = self.file(SettingSource::User) {
            self.user_files.want(TextsAt::File(file));
        }
        self.user_files.read(files);
        self.load(SettingSource::User, shell, false);
        {
            let mut inner = self.inner.borrow_mut();
            let started = inner
                .definitions
                .iter()
                .filter(|(_, definition)| definition.restart_required)
                .filter_map(|(key, _)| Some((key.clone(), inner.current(key)?)))
                .collect();
            inner.started = Some(started);
        }
        (self.user_files).start(own, |cx| reload(SettingSource::User, cx));
        self.project_host.replace(Some(project));
        self.follow_project();
    }

    /// Uses the project settings file of `folder`, or none. When the folder changed,
    /// the values of the former one count no more, and those of the new one do once
    /// they are read.
    pub fn set_project(&self, folder: Option<&Path>) {
        let file = folder.map(|folder| folder.join(PROJECT_SETTINGS_FILE));
        {
            let mut inner = self.inner.borrow_mut();
            if inner.project.file == file {
                return;
            }
            inner.project = Layer {
                file,
                ..Layer::default()
            };
            inner.revision += 1;
        }
        self.follow_project();
    }

    fn follow_project(&self) {
        let files = Rc::<ConfigFiles>::default();
        let file = self.file(SettingSource::Project);
        if let (Some(file), Some(host)) = (file, &*self.project_host.borrow()) {
            files.want(TextsAt::File(file));
            files.start(host, |cx| reload(SettingSource::Project, cx));
        }
        self.project_files.replace(files);
    }

    /// Follows a file beside the user settings file. Its text is among those of
    /// [`Self::user_files`]. Ask for it during activation, as nothing is read before
    /// all modules are active.
    pub fn watch_user_file(&self, name: &str) -> Option<PathBuf> {
        let file = self.file(SettingSource::User)?.with_file_name(name);
        self.user_files.want(TextsAt::File(file.clone()));
        Some(file)
    }

    /// Follows the files with this extension in a folder beside the user settings
    /// file, like [`Self::watch_user_file`]. The folder may be missing.
    pub fn watch_user_folder(&self, name: &str, extension: &str) -> Option<PathBuf> {
        let folder = self.file(SettingSource::User)?.with_file_name(name);
        self.user_files.want(TextsAt::Folder {
            path: folder.clone(),
            extension: extension.to_owned(),
        });
        Some(folder)
    }

    /// The user settings file and the files that modules have beside it.
    pub fn user_files(&self) -> &ConfigFiles {
        &self.user_files
    }

    /// The file of `source`, if there is one. The default has none.
    pub fn file(&self, source: SettingSource) -> Option<PathBuf> {
        self.inner.borrow().layer(source)?.file.clone()
    }

    /// Increases whenever a value in effect, a problem or a file changes.
    pub fn revision(&self) -> u64 {
        self.inner.borrow().revision
    }

    /// Every setting with its value in effect. Sections, and the settings in each,
    /// come in the order in which modules registered them.
    pub fn entries(&self) -> Vec<SettingEntry> {
        let inner = self.inner.borrow();
        (inner.in_order().into_iter())
            .map(|(key, definition)| {
                let (value, source) = inner
                    .effective(key)
                    .unwrap_or_else(|| (definition.default.clone(), SettingSource::Default));
                let pending = inner
                    .current(key)
                    .map(|(current, _)| current)
                    .filter(|current| *current != value);
                SettingEntry {
                    key: key.clone(),
                    owner: definition.owner.clone(),
                    description: definition.description.clone(),
                    options: (definition.options)(),
                    default: definition.default.clone(),
                    value,
                    source,
                    set_by_user: inner.user.values.contains_key(key),
                    restart_required: definition.restart_required,
                    user_only: definition.user_only,
                    pending,
                }
            })
            .collect()
    }

    /// Why the user and project files are not applied, user file first.
    pub fn problems(&self) -> Vec<SettingProblem> {
        let inner = self.inner.borrow();
        (inner.user.problems.iter())
            .chain(&inner.project.problems)
            .cloned()
            .collect()
    }

    /// Says why `value` cannot be the value of `key`, if it cannot.
    pub fn check(&self, key: &str, value: &toml::Value) -> Result<(), String> {
        let validate = (self.inner.borrow().definitions.get(key))
            .map(|definition| Rc::clone(&definition.validate))
            .ok_or_else(|| format!("unknown setting `{key}`"))?;
        validate(value)
    }

    /// Sets `key` to `value` in the user settings file. This applies at once, and the
    /// file is written after that. The rest of it, comments included, stays as it is.
    /// Fails with the reason when the value is refused, or when the file has a mistake
    /// that has to be corrected first.
    pub fn set_user<T: Serialize>(
        &self,
        key: &str,
        value: &T,
        shell: &mut Shell,
    ) -> Result<(), String> {
        let written = toml::Value::try_from(value).map_err(|error| error.to_string())?;
        self.check(key, &written)?;
        let name = key.to_owned();
        self.rewrite_user(key, shell, move |text| with_value(text, &name, &written))
    }

    /// Takes the value of `key` out of the user settings file, so that the
    /// setting has its default again. The rest of the file stays as it is.
    pub fn reset_user(&self, key: &str, shell: &mut Shell) -> Result<(), String> {
        let name = key.to_owned();
        self.rewrite_user(key, shell, move |text| without_value(text, &name))
    }

    /// Changes what the user settings file says about `key`, or a new file, and
    /// applies it. The setting that `key` replaces goes. Refuses a text that could not
    /// be applied.
    fn rewrite_user(
        &self,
        key: &str,
        shell: &mut Shell,
        change: impl Fn(&str) -> Result<String, String> + 'static,
    ) -> Result<(), String> {
        let path = (self.file(SettingSource::User)).ok_or("no user settings file is configured")?;
        let describe = |reason: String| format!("cannot change {}: {reason}", path.display());
        let template = self.template(SettingSource::User);
        let former = (self.inner.borrow().definitions.get(key))
            .and_then(|definition| definition.replaced.as_ref().map(|(former, _)| *former));
        let change = move |text: Option<&str>| {
            let changed = change(text.unwrap_or(&template))?;
            match former {
                Some(former) => without_value(&changed, former),
                None => Ok(changed),
            }
        };
        let text = (self.user_files.text(&path).transpose()).map_err(describe)?;
        let changed = change(text.as_deref()).map_err(describe)?;
        let table = toml::from_str(&changed)
            .map_err(|error: toml::de::Error| describe(error.message().to_owned()))?;
        let checked = (self.inner.borrow()).validate(&path, SettingSource::User, table);
        if let Err(problems) = checked {
            let first = problems.first().map(ToString::to_string);
            return Err(format!(
                "Correct the settings file first: {}",
                first.unwrap_or_default()
            ));
        }
        self.user_files.change(&path, change).map_err(describe)?;
        // The user knows of this change. Only one of the file itself is reported.
        self.load(SettingSource::User, shell, false);
        Ok(())
    }

    /// What a new settings file starts with: comments that describe every setting it
    /// can have.
    pub fn template(&self, source: SettingSource) -> String {
        let mut text = String::from(match source {
            SettingSource::Project => {
                "# RetroWork project settings, shared with everyone who opens this project.\n\
                 # Values here override the user settings and the defaults.\n"
            }
            _ => {
                "# RetroWork user settings. Values here override the defaults;\n\
                 # a project's .retrowork/settings.toml overrides these.\n"
            }
        });
        text.push_str(
            "# Remove the leading `# ` of a setting and of its [section] to change it.\n\
             # Do not put passwords, tokens or other secrets here.\n",
        );
        let inner = self.inner.borrow();
        let mut section = "";
        for (key, definition) in inner.in_order() {
            if definition.user_only && source == SettingSource::Project {
                continue;
            }
            let (head, name) = key.split_once('.').expect("keys are checked");
            if head != section {
                section = head;
                text.push_str(&format!("\n# [{head}]\n"));
            }
            for line in definition.description.lines() {
                text.push_str(&format!("# {line}\n"));
            }
            let mut options = (definition.options)();
            if !options.is_empty() {
                let which = if definition.is_open {
                    options.truncate(MAX_EXAMPLES);
                    "For example"
                } else {
                    "One of"
                };
                text.push_str(&format!("# {which} {}.\n", listed(&options)));
            }
            if definition.restart_required {
                text.push_str("# Takes effect after a restart.\n");
            }
            text.push_str(&format!("# {name} = {}\n", definition.default));
        }
        text
    }

    /// The value in effect, as TOML.
    fn value(&self, key: &str) -> Option<toml::Value> {
        self.inner.borrow().effective(key).map(|(value, _)| value)
    }

    /// Applies the text of the file of `source` if every value is valid.
    /// Reports problems that are new, and a change when `announce` is set.
    fn load(&self, source: SettingSource, shell: &mut Shell, announce: bool) {
        let Some(file) = self.file(source) else {
            return;
        };
        let text = match source {
            SettingSource::Project => self.project_files.borrow().text(&file),
            _ => self.user_files.text(&file),
        };
        let read = read_table(&file, text);
        let mut inner = self.inner.borrow_mut();
        let outcome = read.and_then(|table| match table {
            Some(table) => inner.validate(&file, source, table),
            None => Ok(BTreeMap::new()),
        });
        let layer = inner.layer_mut(source).expect("files have layers");
        match outcome {
            Ok(values) => {
                let changed = layer.values != values || !layer.problems.is_empty();
                layer.values = values;
                layer.problems.clear();
                if changed {
                    inner.revision += 1;
                    shell
                        .trace_mut()
                        .record("settings.applied", file.display().to_string());
                    if announce {
                        shell.output().append(
                            format!("Settings applied from {}", file.display()),
                            Tone::Info,
                        );
                    }
                }
            }
            Err(problems) => {
                if layer.problems == problems {
                    return;
                }
                layer.problems = problems.clone();
                inner.revision += 1;
                shell
                    .trace_mut()
                    .record("settings.rejected", file.display().to_string());
                for problem in &problems {
                    shell.output().append(
                        format!("Settings file not applied: {problem}"),
                        Tone::Warning,
                    );
                }
                shell.output().append(
                    format!(
                        "The last valid settings of {} stay in effect.",
                        file.display()
                    ),
                    Tone::Warning,
                );
            }
        }
    }
}

/// Applies a settings file that has another text now.
fn reload(source: SettingSource, cx: &mut CommandContext<'_>) {
    if let Some(settings) = cx.services.get::<Settings>() {
        settings.load(source, cx.shell, true);
    }
}

/// The values of `options` as they are written in a settings file.
fn listed(options: &[(toml::Value, String)]) -> String {
    let values: Vec<_> = options.iter().map(|(value, _)| value.to_string()).collect();
    values.join(", ")
}

/// The place of a value in a settings file, and of its name before it. There is
/// none for a value that is a table of its own.
fn place_of(
    document: &toml_edit::Document<&str>,
    (section, name): (&str, &str),
) -> Option<(Range<usize>, Range<usize>)> {
    let (name, value) = (document.get(section)?.as_table_like()?).get_key_value(name)?;
    Some((name.span()?, value.as_value()?.span()?))
}

/// The settings file `text` with `value` for `key`, and everything else as it is.
fn with_value(text: &str, key: &str, value: &toml::Value) -> Result<String, String> {
    let message = |error: toml_edit::TomlError| error.message().to_owned();
    let (section, name) = key.split_once('.').expect("keys are checked");
    let document = toml_edit::Document::parse(text).map_err(message)?;
    if let Some((_, place)) = place_of(&document, (section, name)) {
        let (before, after) = (&text[..place.start], &text[place.end..]);
        return Ok(format!("{before}{value}{after}"));
    }
    let mut document = document.into_mut();
    let Some(table) = document.get_mut(section) else {
        // Below the comments that a new file starts with.
        let text = text.trim_end();
        return Ok(format!("{text}\n\n[{section}]\n{name} = {value}\n"));
    };
    let value: toml_edit::Value = value.to_string().parse().map_err(message)?;
    (table.as_table_like_mut())
        .ok_or_else(|| format!("`{section}` is not a section"))?
        .insert(name, toml_edit::Item::Value(value));
    Ok(document.to_string())
}

/// The settings file `text` without a value for `key`. Of comments, only one in
/// the same line goes with it.
fn without_value(text: &str, key: &str) -> Result<String, String> {
    let (section, name) = key.split_once('.').expect("keys are checked");
    let document = toml_edit::Document::parse(text)
        .map_err(|error: toml_edit::TomlError| error.message().to_owned())?;
    if let Some((named, value)) = place_of(&document, (section, name)) {
        let start = text[..named.start].rfind('\n').map_or(0, |at| at + 1);
        let end = (text[value.end..].find('\n')).map_or(text.len(), |at| value.end + at + 1);
        let before = text[start..named.start].trim();
        // Anything else before it is another value of a table in one line.
        if before.is_empty() || before == format!("{section}.") {
            return Ok(format!("{}{}", &text[..start], &text[end..]));
        }
    }
    let mut document = document.into_mut();
    if let Some(table) = (document.get_mut(section)).and_then(|table| table.as_table_like_mut()) {
        table.remove(name);
    }
    Ok(document.to_string())
}

impl ModuleResource for Settings {
    fn shutdown(&self) {
        self.user_files.stop();
        self.project_files.borrow().stop();
    }
}

/// Checks that `key` is `section.name` with nonempty lowercase parts.
fn check_key(key: &str) -> Result<(), String> {
    let valid_part = |part: &str| {
        part.starts_with(|c: char| c.is_ascii_lowercase())
            && part
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    };
    match key.split_once('.') {
        Some((section, name)) if valid_part(section) && valid_part(name) => Ok(()),
        _ => Err(format!(
            "setting key `{key}` is not `section.name` in lowercase letters, digits and hyphens"
        )),
    }
}

/// Parses the text of a settings file. A missing file is `None`.
fn read_table(file: &Path, text: Option<Text>) -> Result<Option<toml::Table>, Vec<SettingProblem>> {
    let problem = |reason: String| {
        vec![SettingProblem {
            file: file.to_owned(),
            key: None,
            reason,
        }]
    };
    let Some(text) = text.transpose().map_err(problem)? else {
        return Ok(None);
    };
    text.parse::<toml::Table>().map(Some).map_err(|error| {
        let line = error
            .span()
            .map(|span| text[..span.start].matches('\n').count() + 1);
        problem(match line {
            Some(line) => format!("line {line}: {}", error.message()),
            None => error.message().to_owned(),
        })
    })
}
