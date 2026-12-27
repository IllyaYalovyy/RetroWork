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
//! Files are read once all modules are active, so a setting has its default
//! while modules activate. A watch on the folders that hold the files, or on
//! their nearest existing ancestors while they are missing, reads them again
//! after every change. A setting registered as needing a restart keeps the
//! value it had at start-up, and a later value is reported as pending. Such a
//! setting can be set only in the user file, because start-up comes before any
//! project opens.
//!
//! Settings files are configuration a person writes. Machine-local state, such
//! as open documents or the configuration a project last used, stays in the
//! state files, and no setting is meant to hold a secret.
//!
//! [`ActivationContext::setting`]: crate::ActivationContext::setting

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fmt,
    fs::{self, OpenOptions},
    io::{self, Read as _, Write as _},
    ops::Range,
    os::unix::fs::OpenOptionsExt as _,
    path::{Component, Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use notify::{
    EventKind, RecommendedWatcher, RecursiveMode, Watcher as _,
    event::{AccessKind, AccessMode},
};
use serde::{Serialize, de::DeserializeOwned};

use crate::{
    document_file::DocumentFile,
    id::ModuleId,
    model::Tone,
    services::{Completion, Inbox, ModuleResource, PostError},
    shell::Shell,
};

/// Where a project keeps its settings, relative to the project folder.
pub const PROJECT_SETTINGS_FILE: &str = ".retrowork/settings.toml";

/// The name that stands for every file of a folder among the watched ones.
const ANY_FILE: &str = "*";

/// The most values that a new file names for a setting that allows others, too.
const MAX_EXAMPLES: usize = 5;

/// Largest settings file that is read, in bytes. A larger file is rejected.
pub const MAX_SETTINGS_BYTES: u64 = 1024 * 1024;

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
}

/// Lists values to choose from, each with its name.
type Offers<T> = Box<dyn Fn() -> Vec<(T, String)>>;

/// Refuses a typed value with the reason.
type Check<T> = Box<dyn Fn(&T) -> Result<(), String>>;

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

    /// Checks every value of a parsed file. Either all are accepted or none.
    fn validate(
        &self,
        file: &Path,
        source: SettingSource,
        table: toml::Table,
    ) -> Result<BTreeMap<String, toml::Value>, Vec<SettingProblem>> {
        let mut values = BTreeMap::new();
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
                let key = format!("{section}.{name}");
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
                        Ok(()) => {
                            values.insert(key, value);
                        }
                        Err(reason) => problem(key, reason),
                    },
                }
            }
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
    watch: RefCell<Option<Watch>>,
    user_files: RefCell<Vec<PathBuf>>,
    file_watch_revision: Cell<u64>,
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
            watch: RefCell::new(None),
            user_files: RefCell::new(Vec::new()),
            file_watch_revision: Cell::new(0),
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

    /// Starts watching the files, then reads them once every module is active
    /// and fixes the values of settings that need a restart from that read.
    /// Changes are read again on the UI thread through `inbox`.
    pub(crate) fn start(&self, shell: &mut Shell, inbox: Inbox) {
        // Watching before reading means a change made around the first read
        // is either part of it or notified afterwards.
        *self.watch.borrow_mut() = Some(Watch::new(inbox));
        self.rewatch(shell);
        for source in [SettingSource::User, SettingSource::Project] {
            self.load(source, shell, false);
        }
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
    }

    /// Uses the project settings file of `folder`, or none. When the folder
    /// changed, watches the new file first and then reads it, so a change made
    /// meanwhile is not missed.
    pub fn set_project(&self, folder: Option<&Path>, shell: &mut Shell) {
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
        self.rewatch(shell);
        self.load(SettingSource::Project, shell, true);
    }

    /// Reads both files again, as after a change notification. Watches move
    /// first to the folders that exist now, so a change made meanwhile is
    /// either read here or notified again.
    pub fn reload(&self, shell: &mut Shell) {
        self.rewatch(shell);
        for source in [SettingSource::User, SettingSource::Project] {
            self.load(source, shell, true);
        }
        self.file_watch_revision
            .set(self.file_watch_revision.get() + 1);
    }

    /// Watches a file beside the user settings file. Register its basename
    /// during activation, before the settings watcher starts.
    pub fn watch_user_file(&self, name: &str) -> Option<PathBuf> {
        let file = self.file(SettingSource::User)?.with_file_name(name);
        self.user_files.borrow_mut().push(file.clone());
        Some(file)
    }

    /// Watches the files of a folder beside the user settings file, like
    /// [`Self::watch_user_file`]. The folder may be missing at first.
    pub fn watch_user_folder(&self, name: &str) -> Option<PathBuf> {
        let folder = self.file(SettingSource::User)?.with_file_name(name);
        self.user_files.borrow_mut().push(folder.join(ANY_FILE));
        Some(folder)
    }

    /// Changes after each watched-file notification is delivered. Callers
    /// should compare the contents of their own file before applying changes.
    pub fn file_watch_revision(&self) -> u64 {
        self.file_watch_revision.get()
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

    /// Creates the file of `source` if it does not exist, with every
    /// registered setting described in comments, and returns its path. An
    /// existing file is left untouched.
    pub fn create_file(&self, source: SettingSource, shell: &mut Shell) -> Result<PathBuf, String> {
        let file = self.file(source).ok_or_else(|| match source {
            SettingSource::Project => "no project is open".to_owned(),
            _ => "no user settings file is configured".to_owned(),
        })?;
        let describe = |error: io::Error| format!("cannot create {}: {error}", file.display());
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder).map_err(describe)?;
        }
        match OpenOptions::new().write(true).create_new(true).open(&file) {
            Ok(mut created) => created
                .write_all(self.template(source).as_bytes())
                .map_err(describe)?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(describe(error)),
        }
        // Watch the new folder at once rather than after its notification.
        self.rewatch(shell);
        Ok(file)
    }

    /// Says why `value` cannot be the value of `key`, if it cannot.
    pub fn check(&self, key: &str, value: &toml::Value) -> Result<(), String> {
        let validate = (self.inner.borrow().definitions.get(key))
            .map(|definition| Rc::clone(&definition.validate))
            .ok_or_else(|| format!("unknown setting `{key}`"))?;
        validate(value)
    }

    /// Writes `value` for `key` into the user settings file, which then
    /// applies as after any other edit of the file. The rest of the file,
    /// comments included, stays as it is. Fails with the reason when the value
    /// is refused, or when the file has a mistake that has to be corrected
    /// first.
    pub fn set_user<T: Serialize>(
        &self,
        key: &str,
        value: &T,
        shell: &mut Shell,
    ) -> Result<(), String> {
        let written = toml::Value::try_from(value).map_err(|error| error.to_string())?;
        self.check(key, &written)?;
        self.rewrite_user(shell, |text| with_value(text, key, &written))
    }

    /// Takes the value of `key` out of the user settings file, so that the
    /// setting has its default again. The rest of the file stays as it is.
    pub fn reset_user(&self, key: &str, shell: &mut Shell) -> Result<(), String> {
        self.rewrite_user(shell, |text| without_value(text, key))
    }

    /// Changes the text of the user settings file and applies it. Refuses to
    /// write a file that could not be applied.
    fn rewrite_user(
        &self,
        shell: &mut Shell,
        change: impl FnOnce(&str) -> Result<String, String>,
    ) -> Result<(), String> {
        let path = self.create_file(SettingSource::User, shell)?;
        let describe =
            |reason: &dyn fmt::Display| format!("cannot change {}: {reason}", path.display());
        let mut file =
            DocumentFile::open(&path, MAX_SETTINGS_BYTES).map_err(|error| describe(&error))?;
        let changed = change(&file.text()).map_err(|reason| describe(&reason))?;
        let table = toml::from_str(&changed)
            .map_err(|error: toml::de::Error| describe(&error.message()))?;
        let checked = (self.inner.borrow()).validate(&path, SettingSource::User, table);
        if let Err(problems) = checked {
            let first = problems.first().map(ToString::to_string);
            return Err(format!(
                "Correct the settings file first: {}",
                first.unwrap_or_default()
            ));
        }
        file.save(changed.into())
            .map_err(|error| describe(&error))?;
        // The user knows of this change. Only one of the file itself is reported.
        self.rewatch(shell);
        self.load(SettingSource::User, shell, false);
        Ok(())
    }

    /// Comment text that starts a new settings file.
    fn template(&self, source: SettingSource) -> String {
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

    /// Reads the file of `source` and applies it if every value is valid.
    /// Reports problems that are new, and a change when `announce` is set.
    fn load(&self, source: SettingSource, shell: &mut Shell, announce: bool) {
        let Some(file) = self.file(source) else {
            return;
        };
        let read = read_table(&file);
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

    fn watched_entries(&self) -> Vec<PathBuf> {
        let mut entries = Vec::new();
        for file in [SettingSource::User, SettingSource::Project]
            .into_iter()
            .filter_map(|source| self.file(source))
            .chain(self.user_files.borrow().iter().cloned())
        {
            watch_entries(file, &mut entries);
        }
        entries.sort();
        entries.dedup();
        entries
    }

    /// Watches the folders that hold the files, or their nearest existing
    /// ancestors.
    fn rewatch(&self, shell: &mut Shell) {
        let mut watch = self.watch.borrow_mut();
        let Some(watch) = watch.as_mut() else {
            return;
        };
        let files = self.watched_entries();
        let mut errors = watch.follow(files.clone());
        // A link could have changed before its directory was first watched.
        // Any later replacement is covered by the watch we just placed.
        let current = self.watched_entries();
        if current != files {
            errors = watch.follow(current);
        }
        for error in errors {
            shell.output().append(
                format!("Settings files are not watched for changes: {error}"),
                Tone::Warning,
            );
        }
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
        self.watch.borrow_mut().take();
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

/// Reads and parses a settings file. A missing file is `None`.
fn read_table(file: &Path) -> Result<Option<toml::Table>, Vec<SettingProblem>> {
    let problem = |reason: String| {
        vec![SettingProblem {
            file: file.to_owned(),
            key: None,
            reason,
        }]
    };
    let Some(text) = read_config_text(file, MAX_SETTINGS_BYTES).map_err(problem)? else {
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

/// Reads a UTF-8 configuration file up to `max_bytes`. Missing files return
/// `None`. Opening a FIFO or other special file does not block the caller.
pub fn read_config_text(file: &Path, max_bytes: u64) -> Result<Option<String>, String> {
    // Opening without blocking keeps a FIFO with no writer from stopping
    // the UI thread; only a regular file is then read.
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(file);
    let opened = match opened {
        Ok(opened) => opened,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot be read: {error}")),
    };
    match opened.metadata() {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err("cannot be read: it is not a regular file".into()),
        Err(error) => return Err(format!("cannot be read: {error}")),
    }
    let mut text = String::new();
    opened
        .take(max_bytes.saturating_add(1))
        .read_to_string(&mut text)
        .map_err(|error| format!("cannot be read: {error}"))?;
    if text.len() as u64 > max_bytes {
        return Err(format!("is larger than {} KiB", max_bytes / 1024));
    }
    Ok(Some(text))
}

/// Records the link entries and the final file under their physical
/// parents. If a path is missing, watch for its first missing entry so
/// creating it can advance the watch. Bound traversal through link cycles.
fn watch_entries(mut path: PathBuf, entries: &mut Vec<PathBuf>) {
    'links: for _ in 0..=40 {
        let mut resolved = PathBuf::new();
        let mut components = path.components();
        while let Some(component) = components.next() {
            match component {
                Component::ParentDir => {
                    resolved.pop();
                    continue;
                }
                Component::Normal(_) => resolved.push(component),
                _ => {
                    resolved.push(component);
                    continue;
                }
            }
            let Ok(metadata) = resolved.symlink_metadata() else {
                break;
            };
            if metadata.is_symlink() {
                entries.push(resolved.clone());
                let Ok(target) = fs::read_link(&resolved) else {
                    return;
                };
                resolved.pop();
                path = resolved.join(target).join(components.as_path());
                continue 'links;
            }
            if !metadata.is_dir() {
                break;
            }
        }
        entries.push(resolved);
        return;
    }
}

/// A watch of the folders holding the settings files, or of their nearest
/// existing ancestors while they are missing. Only events that can change a
/// settings file or one of its folders count; one pending read covers any
/// number of them.
struct Watch {
    inbox: Inbox,
    files: Arc<Mutex<Vec<PathBuf>>>,
    folders: Vec<PathBuf>,
    watcher: Option<RecommendedWatcher>,
}

impl Watch {
    fn new(inbox: Inbox) -> Self {
        Self {
            inbox,
            files: Arc::default(),
            folders: Vec::new(),
            watcher: None,
        }
    }

    /// Watches the nearest watchable folder above each of `files`, then stops
    /// watching folders no longer needed, including farther folders that a
    /// nearer one replaced while placing, so coverage never lapses and
    /// `folders` names exactly the watches in place. Every needed folder is
    /// watched again, because one that was removed and created again lost its
    /// earlier watch. Returns why files could not be watched.
    fn follow(&mut self, files: Vec<PathBuf>) -> Vec<notify::Error> {
        *self.files.lock().unwrap_or_else(PoisonError::into_inner) = files.clone();
        let watcher = match &mut self.watcher {
            Some(watcher) => watcher,
            None => match self.start() {
                Ok(watcher) => self.watcher.insert(watcher),
                Err(error) => return vec![error],
            },
        };
        let Placement {
            folders,
            superseded,
            errors,
        } = place(&files, |folder| {
            // A folder can become a link after resolving the settings path.
            // Let placement fall back to its parent until we resolve again.
            if folder.canonicalize().as_deref().ok() != Some(folder) {
                return Err(notify::Error::path_not_found().add_path(folder.to_owned()));
            }
            watcher.watch(folder, RecursiveMode::NonRecursive)
        });
        let mut unneeded: Vec<&PathBuf> = (self.folders.iter().chain(&superseded))
            .filter(|folder| !folders.contains(folder))
            .collect();
        unneeded.sort();
        unneeded.dedup();
        for folder in unneeded {
            let _ = watcher.unwatch(folder);
        }
        self.folders = folders;
        errors
    }

    fn start(&self) -> notify::Result<RecommendedWatcher> {
        let files = Arc::clone(&self.files);
        let inbox = self.inbox.clone();
        let pending = Arc::new(AtomicBool::new(false));
        notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            // An error may mean lost events, so it is treated as a change.
            let relevant = event.map_or(true, |event| {
                let files = files.lock().unwrap_or_else(PoisonError::into_inner);
                event.need_rescan() || (can_change(&event.kind) && touches(&event, &files))
            });
            if !relevant || pending.swap(true, Ordering::AcqRel) {
                return;
            }
            let clear = Arc::clone(&pending);
            let read: Completion = Box::new(move |cx| {
                // Cleared before reading, so an edit made during the read is
                // notified again.
                clear.store(false, Ordering::Release);
                if let Some(settings) = cx.services.get::<Settings>() {
                    settings.reload(cx.shell);
                }
            });
            // The watcher's own thread must never wait: changing watches waits
            // for it. A full inbox hands the read to a thread that waits for
            // room. `pending` stays set until the read runs, so there is at
            // most one such thread, and a closed inbox ends its wait.
            let Err(rejected) = inbox.try_post(read) else {
                return;
            };
            if rejected.reason != PostError::Full {
                return;
            }
            let retry = inbox.clone();
            let completion = rejected.completion;
            let spawned = std::thread::Builder::new()
                .name("settings-retry".into())
                .spawn(move || {
                    let _ = retry.post_blocking(completion);
                });
            if spawned.is_err() {
                pending.store(false, Ordering::Release);
            }
        })
    }
}

/// Where the watches of the settings files ended up.
#[derive(Debug, Default)]
struct Placement {
    /// The folders that stay watched, sorted and without repeats.
    folders: Vec<PathBuf>,
    /// Folders watched on the way that a nearer folder replaced.
    superseded: Vec<PathBuf>,
    /// One error for each file none of whose folders could be watched.
    errors: Vec<notify::Error>,
}

/// Watches, for each of `files`, the nearest folder above it that exists and
/// that `watch` accepts; a folder that vanished or refuses a watch passes to
/// its parent.
fn place(files: &[PathBuf], mut watch: impl FnMut(&Path) -> notify::Result<()>) -> Placement {
    let mut placement = Placement::default();
    for file in files {
        match watch_nearest(file, &mut watch, &mut placement.superseded) {
            Ok(folder) => placement.folders.push(folder),
            Err(error) => placement.errors.push(error),
        }
    }
    placement.folders.sort();
    placement.folders.dedup();
    placement
}

/// Watches the nearest existing folder above `file` that `watch` accepts.
/// A folder created below the watched one before its watch began would bring
/// no event, and changes inside it none either, so after each watch this
/// looks again and watches a nearer folder that has appeared, recording the
/// farther one in `superseded`. Each recheck tries again every existing
/// folder nearer than the watched one, including any whose watch failed, as
/// it may have been recreated. A round goes on only when it watched a nearer
/// folder, so there are at most as many rounds as folders above the file,
/// and each folder is tried at most once per round.
fn watch_nearest(
    file: &Path,
    watch: &mut impl FnMut(&Path) -> notify::Result<()>,
    superseded: &mut Vec<PathBuf>,
) -> notify::Result<PathBuf> {
    let mut failure = notify::Error::path_not_found().add_path(file.to_owned());
    let mut watched: Option<&Path> = None;
    loop {
        let candidates: Vec<&Path> = file
            .ancestors()
            .skip(1)
            .take_while(|folder| Some(*folder) != watched)
            .filter(|folder| folder.is_dir())
            .collect();
        let mut nearer = None;
        for folder in candidates {
            match watch(folder) {
                Ok(()) => {
                    nearer = Some(folder);
                    break;
                }
                Err(error) => failure = error,
            }
        }
        let Some(folder) = nearer else { break };
        superseded.extend(watched.map(Path::to_path_buf));
        watched = Some(folder);
    }
    watched.map(Path::to_path_buf).ok_or(failure)
}

/// Whether an event of `kind` can change a file's contents or presence.
/// Opening and reading do not, so the reads that follow a change cause no
/// further reads.
fn can_change(kind: &EventKind) -> bool {
    match kind {
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
        EventKind::Access(_) => false,
        _ => true,
    }
}

/// Whether `event` names a settings file or a folder above one.
fn touches(event: &notify::Event, files: &[PathBuf]) -> bool {
    let is_meant = |path: &PathBuf, file: &PathBuf| {
        file.starts_with(path) || (file.ends_with(ANY_FILE) && file.parent() == path.parent())
    };
    (event.paths.iter()).any(|path| files.iter().any(|file| is_meant(path, file)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_or_vanished_folder_passes_to_its_parent() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        fs::create_dir_all(root.join("refused")).unwrap();
        fs::create_dir_all(root.join("vanished")).unwrap();
        let files = [
            root.join("refused/settings.toml"),
            root.join("vanished/settings.toml"),
        ];
        let mut tried = Vec::new();
        let Placement {
            folders,
            superseded,
            errors,
        } = place(&files, |folder| {
            tried.push(folder.to_path_buf());
            if folder.ends_with("refused") {
                Err(notify::Error::generic("refused"))
            } else if folder.ends_with("vanished") {
                Err(notify::Error::path_not_found())
            } else {
                Ok(())
            }
        });
        assert!(errors.is_empty(), "{errors:?}");
        assert!(superseded.is_empty(), "{superseded:?}");
        assert_eq!(folders, [root.to_path_buf()]);
        // Each refusing folder is tried again once after its parent is
        // watched; refusing again ends the placement of that file.
        assert_eq!(
            tried,
            [
                root.join("refused"),
                root.to_path_buf(),
                root.join("refused"),
                root.join("vanished"),
                root.to_path_buf(),
                root.join("vanished"),
            ]
        );
    }

    #[test]
    fn a_folder_recreated_after_its_watch_failed_is_watched_again() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let folder = root.join(".retrowork");
        fs::create_dir(&folder).unwrap();
        let files = [folder.join("settings.toml")];
        let mut tried = Vec::new();
        let Placement {
            folders,
            superseded,
            errors,
        } = place(&files, |asked| {
            tried.push(asked.to_path_buf());
            if asked == folder && tried.len() == 1 {
                fs::remove_dir(&folder).unwrap();
                return Err(notify::Error::path_not_found());
            }
            if asked == root {
                fs::create_dir(&folder).unwrap();
            }
            Ok(())
        });
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(tried, [folder.clone(), root.to_path_buf(), folder.clone()]);
        assert_eq!(folders, std::slice::from_ref(&folder));
        assert_eq!(superseded, [root.to_path_buf()]);
    }

    #[test]
    fn a_file_without_a_watchable_folder_does_not_stop_the_others() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        fs::create_dir_all(root.join("one")).unwrap();
        fs::create_dir_all(root.join("two")).unwrap();
        let files = [
            root.join("one/settings.toml"),
            root.join("two/settings.toml"),
        ];
        let accepted = root.join("two");
        let Placement {
            folders, errors, ..
        } = place(&files, |folder| {
            if folder == accepted {
                Ok(())
            } else {
                Err(notify::Error::generic("refused"))
            }
        });
        assert_eq!(folders, std::slice::from_ref(&accepted));
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].to_string(), "refused");
    }

    #[test]
    fn a_folder_that_appears_while_its_parent_is_watched_is_watched_too() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let files = [root.join(".retrowork/settings.toml")];
        let mut tried = Vec::new();
        let Placement {
            folders,
            superseded,
            errors,
        } = place(&files, |folder| {
            tried.push(folder.to_path_buf());
            if folder == root {
                fs::create_dir(root.join(".retrowork")).unwrap();
            }
            Ok(())
        });
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(tried, [root.to_path_buf(), root.join(".retrowork")]);
        assert_eq!(folders, [root.join(".retrowork")]);
        assert_eq!(superseded, [root.to_path_buf()]);
    }

    #[test]
    fn a_save_in_a_folder_created_during_placement_is_notified() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let file = root.join(".retrowork/settings.toml");
        let (sender, receiver) = std::sync::mpsc::channel();
        let mut watcher = notify::recommended_watcher(sender).unwrap();
        let mut created = false;
        let placement = place(std::slice::from_ref(&file), |folder| {
            let watched = watcher.watch(folder, RecursiveMode::NonRecursive);
            if !created {
                created = true;
                fs::create_dir(root.join(".retrowork")).unwrap();
            }
            watched
        });
        assert_eq!(placement.folders, [root.join(".retrowork")]);
        expect_event_for(&file, &receiver);
    }

    #[test]
    fn a_save_in_a_folder_recreated_during_placement_is_notified() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let folder = root.join(".retrowork");
        fs::create_dir(&folder).unwrap();
        let file = folder.join("settings.toml");
        let (sender, receiver) = std::sync::mpsc::channel();
        let mut watcher = notify::recommended_watcher(sender).unwrap();
        let mut failed = false;
        let placement = place(std::slice::from_ref(&file), |asked| {
            if asked == folder && !failed {
                failed = true;
                fs::remove_dir(&folder).unwrap();
            } else if asked == root {
                // Recreated before the parent's watch begins, so the parent
                // sees no event for it.
                fs::create_dir(&folder).unwrap();
            }
            watcher.watch(asked, RecursiveMode::NonRecursive)
        });
        assert!(failed);
        assert_eq!(placement.folders, std::slice::from_ref(&folder));
        expect_event_for(&file, &receiver);
    }

    /// Saves `file` and waits, at most ten seconds, for an event that names it.
    fn expect_event_for(
        file: &Path,
        receiver: &std::sync::mpsc::Receiver<notify::Result<notify::Event>>,
    ) {
        fs::write(file, "[sample]\nlimit = 1\n").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let event = receiver
                .recv_timeout(left)
                .expect("an event for the saved file")
                .unwrap();
            if event.paths.iter().any(|path| path == file) {
                break;
            }
        }
    }
}
