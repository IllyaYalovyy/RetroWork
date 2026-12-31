//! Settings through the public API: how a module registers them, how the
//! files are layered and checked, and how changes reach a running platform.

use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use retrowork_host::{
    files::{Access, FileSystem as _, Guarded, Memory},
    work::Question as _,
};
use retrowork_platform::{
    ActivationContext, ActivationError, INBOX_CAPACITY, Module, ModuleManifest, ModuleState,
    PersistedState, Platform, Setting, SettingDefinition, SettingEntry, SettingSource, StateStore,
    config_files::MAX_CONFIG_BYTES,
    core::SETTING_RESTORE_DOCUMENTS,
    document_file::EnsureFile,
    settings::PROJECT_SETTINGS_FILE,
    state::{PersistedDocument, STATE_SCHEMA_VERSION},
};
use semver::Version;
use serde::{Deserialize, Serialize};

type Activate = Box<dyn Fn(&mut ActivationContext<'_>) -> Result<(), ActivationError>>;

struct TestModule {
    id: &'static str,
    activate: Activate,
}

impl Module for TestModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(self.id, self.id, Version::new(1, 0, 0))
    }
    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        (self.activate)(cx)
    }
}

fn module(
    id: &'static str,
    activate: impl Fn(&mut ActivationContext<'_>) -> Result<(), ActivationError> + 'static,
) -> TestModule {
    TestModule {
        id,
        activate: Box::new(activate),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Mode {
    Fast,
    Thorough,
}

/// The handles a sample module registers.
#[derive(Default)]
struct Handles {
    limit: Option<Setting<u32>>,
    mode: Option<Setting<Mode>>,
    program: Option<Setting<String>>,
}

/// A module with a checked number, an enumeration, a text that needs a
/// restart and a user-only text, and the handles it got.
fn sample() -> (TestModule, Rc<RefCell<Handles>>) {
    let handles = Rc::new(RefCell::new(Handles::default()));
    let kept = Rc::clone(&handles);
    let module = module("sample", move |cx| {
        let limit = cx.setting(
            SettingDefinition::new("sample.limit", 200, "Most results shown.").check(|value| {
                if (1..=1000).contains(value) {
                    Ok(())
                } else {
                    Err("must be between 1 and 1000".into())
                }
            }),
        )?;
        let mode = SettingDefinition::new("sample.mode", Mode::Fast, "How hard to look.");
        let modes = [(Mode::Fast, "Quickly"), (Mode::Thorough, "With Care")];
        let former = |value: &toml::Value| value.as_bool()?.then_some(Mode::Thorough);
        let mode = cx.setting(mode.one_of(modes).replaces("search.careful", former))?;
        let program = cx.setting(
            SettingDefinition::new("tools.program", "tool".to_owned(), "Program to start.")
                .restart_required(),
        )?;
        cx.setting(
            SettingDefinition::new("tools.editor", "vi".to_owned(), "Editor to start.")
                .offers(|| vec![("ed".to_owned(), "The Standard".to_owned())])
                .user_only(),
        )?;
        *kept.borrow_mut() = Handles {
            limit: Some(limit),
            mode: Some(mode),
            program: Some(program),
        };
        Ok(())
    });
    (module, handles)
}

struct Fixture {
    folder: tempfile::TempDir,
    platform: Platform,
    handles: Rc<RefCell<Handles>>,
}

impl Fixture {
    /// Starts a platform whose user file has `user` (none if `None`).
    fn start(user: Option<&str>) -> Self {
        let folder = tempfile::tempdir().unwrap();
        fs::create_dir_all(folder.path().join("config")).unwrap();
        fs::create_dir_all(folder.path().join("project/.retrowork")).unwrap();
        if let Some(text) = user {
            fs::write(folder.path().join("config/settings.toml"), text).unwrap();
        }
        Self::launch(folder)
    }

    /// Starts a platform on the files of `folder`, as far as they exist.
    fn launch(folder: tempfile::TempDir) -> Self {
        let (sample, handles) = sample();
        let platform = Platform::builder()
            .module(sample)
            .user_settings(folder.path().join("config/settings.toml"))
            .build();
        Self {
            folder,
            platform,
            handles,
        }
    }

    /// Fills the inbox, once the start has left nothing in it.
    fn fill_inbox(&mut self) {
        self.platform.settle(Duration::from_secs(10));
        let inbox = self.platform.services().inbox();
        for _ in 0..INBOX_CAPACITY {
            assert!(inbox.try_post(Box::new(|_| {})).is_ok());
        }
    }

    fn user_file(&self) -> PathBuf {
        self.folder.path().join("config/settings.toml")
    }

    fn project(&self) -> PathBuf {
        self.folder.path().join("project")
    }

    fn project_file(&self) -> PathBuf {
        self.project().join(PROJECT_SETTINGS_FILE)
    }

    fn open_project(&mut self) {
        let settings = self.platform.settings();
        settings.set_project(Some(&self.project()));
    }

    fn limit(&self) -> u32 {
        self.handles.borrow().limit.as_ref().unwrap().get()
    }

    fn entry(&self, key: &str) -> SettingEntry {
        (self.platform.settings().entries().into_iter())
            .find(|entry| entry.key == key)
            .unwrap_or_else(|| panic!("no setting {key}"))
    }

    fn output(&self) -> String {
        output(&self.platform)
    }

    fn problems(&self) -> Vec<String> {
        let problems = self.platform.settings().problems();
        problems.iter().map(ToString::to_string).collect()
    }

    /// Pumps the platform until `done` holds, as a front end does when a work
    /// wakes it.
    fn pump_until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            self.platform.wait(Duration::from_millis(50));
            self.platform.pump();
        }
    }

    /// Waits until the user file has this text.
    fn expect_written(&mut self, text: &str) {
        self.pump_until("the user file is written", |fixture| {
            fs::read_to_string(fixture.user_file()).is_ok_and(|written| written == text)
        });
    }
}

fn output(platform: &Platform) -> String {
    let lines = platform.shell().output().lines();
    let lines: Vec<_> = lines.iter().map(|line| line.text.as_str()).collect();
    lines.join("\n")
}

#[test]
fn defaults_apply_without_files_and_are_documented() {
    let fixture = Fixture::start(None);
    assert_eq!(fixture.limit(), 200);
    let entries = fixture.platform.settings().entries();
    let keys: Vec<_> = entries.iter().map(|entry| entry.key.as_str()).collect();
    assert_eq!(
        keys,
        [
            SETTING_RESTORE_DOCUMENTS,
            "workbench.profiles",
            "workbench.toolbar-groups",
            "sample.limit",
            "sample.mode",
            "tools.program",
            "tools.editor",
        ]
    );
    let limit = fixture.entry("sample.limit");
    assert_eq!(limit.owner.as_str(), "sample");
    assert_eq!(limit.description, "Most results shown.");
    assert_eq!((limit.value, limit.default), (200.into(), 200.into()));
    assert_eq!(limit.source, SettingSource::Default);
    assert!(!limit.restart_required && limit.pending.is_none());
    let mode = fixture.entry("sample.mode");
    assert_eq!(mode.value, "fast".into());
    assert_eq!(mode.options[1], ("thorough".into(), "With Care".into()));
    let program = fixture.entry("tools.program");
    assert!(program.restart_required && program.user_only);
    let editor = fixture.entry("tools.editor");
    assert!(!editor.restart_required && editor.user_only);
    assert_eq!(editor.options, [("ed".into(), "The Standard".to_owned())]);
    let another = fixture
        .platform
        .settings()
        .check("tools.editor", &"nano".into());
    assert_eq!(another, Ok(()));
    assert!(fixture.platform.settings().problems().is_empty());
    assert_eq!(
        fixture.platform.settings().file(SettingSource::User),
        Some(fixture.user_file())
    );
    assert_eq!(
        fixture.platform.settings().file(SettingSource::Project),
        None
    );
    assert_eq!(
        fixture.platform.settings().file(SettingSource::Default),
        None
    );
}

#[test]
fn project_file_overrides_user_file_which_overrides_defaults() {
    let mut fixture = Fixture::start(Some("[sample]\nlimit = 50\nmode = \"thorough\"\n"));
    assert_eq!(fixture.limit(), 50);
    assert_eq!(fixture.entry("sample.limit").source, SettingSource::User);
    assert_eq!(
        fixture.handles.borrow().mode.as_ref().unwrap().get(),
        Mode::Thorough
    );

    fs::write(fixture.project_file(), "# shared\n[sample]\nlimit = 7\n").unwrap();
    fixture.open_project();
    fixture.pump_until("the project file", |fixture| fixture.limit() == 7);
    let limit = fixture.entry("sample.limit");
    assert_eq!(
        (limit.value, limit.source),
        (7.into(), SettingSource::Project)
    );
    // A value the project leaves alone still comes from the user file.
    assert_eq!(fixture.entry("sample.mode").source, SettingSource::User);
    assert_eq!(
        fixture.platform.settings().file(SettingSource::Project),
        Some(fixture.project_file())
    );

    // Opening the same project again reads nothing new.
    let revision = fixture.platform.settings().revision();
    fixture.open_project();
    assert_eq!(fixture.platform.settings().revision(), revision);

    let settings = fixture.platform.settings();
    settings.set_project(None);
    assert_eq!(fixture.limit(), 50);
    assert_eq!(settings.file(SettingSource::Project), None);
}

#[test]
fn an_invalid_file_is_rejected_whole_and_reports_file_key_and_reason() {
    let mut fixture = Fixture::start(Some(
        "[sample]\nlimit = 5000\nmode = \"fast\"\ncolour = \"red\"\n[other]\nkey = 1\n",
    ));
    // Start-up went on; the file's valid mode is not applied either.
    assert!((fixture.platform.modules().iter()).all(|report| report.state == ModuleState::Active));
    assert_eq!(fixture.limit(), 200);
    assert_eq!(fixture.entry("sample.mode").source, SettingSource::Default);
    let problems = fixture.problems();
    let file = fixture.user_file().display().to_string();
    assert_eq!(
        problems,
        [
            format!("{file}: other.key: unknown setting"),
            format!("{file}: sample.colour: unknown setting"),
            format!("{file}: sample.limit: must be between 1 and 1000"),
        ]
    );
    let output = fixture.output();
    assert!(
        output.contains(&format!(
            "Settings file not applied: {file}: sample.limit: must be between 1 and 1000"
        )),
        "{output}"
    );
    assert!(output.contains("The last valid settings of"), "{output}");

    // A valid project file applies while the user file stays rejected.
    fs::write(fixture.project_file(), "[sample]\nlimit = 9\n").unwrap();
    fixture.open_project();
    fixture.pump_until("the project file", |fixture| fixture.limit() == 9);
    assert_eq!(fixture.platform.settings().problems().len(), 3);
}

#[test]
fn the_last_valid_values_stay_when_a_file_becomes_invalid() {
    let mut fixture = Fixture::start(None);
    fs::write(fixture.project_file(), "[sample]\nlimit = 40\n").unwrap();
    fixture.open_project();
    fixture.pump_until("the project file", |fixture| fixture.limit() == 40);
    let settings = fixture.platform.settings();
    let project = fixture.project_file().display().to_string();
    for (text, problem) in [
        (
            "[sample]\nlimit = \"many\"\n",
            format!("{project}: sample.limit: invalid type: string \"many\", expected u32"),
        ),
        (
            "[sample]\nlimit = 3\nmode = \"slow\"\n",
            format!(
                "{project}: sample.mode: unknown variant `slow`, expected `fast` or `thorough`"
            ),
        ),
        (
            "[sample]\nlimit = 3\n\nlimit = = 4\n",
            format!("{project}: line 4: invalid string\nexpected `\"`, `'`"),
        ),
        (
            "limit = 3\n",
            format!(
                "{project}: limit: unknown setting; write settings as `name = value` inside their `[section]` table"
            ),
        ),
        (
            "[tools]\nprogram = \"other\"\n",
            format!(
                "{project}: tools.program: needs a restart and is read before a project opens, so it can be set only in the user settings file"
            ),
        ),
        (
            "[tools]\neditor = \"other\"\n",
            format!("{project}: tools.editor: can be set only in the user settings file"),
        ),
    ] {
        fs::write(fixture.project_file(), text).unwrap();
        fixture.pump_until(
            &problem,
            |fixture| matches!(&fixture.problems()[..], [only] if only.starts_with(&problem)),
        );
        assert_eq!(fixture.limit(), 40, "{text}");
        assert_eq!(fixture.entry("sample.limit").source, SettingSource::Project);
    }

    // The same problem is reported once, however often the file is read.
    let reports = |fixture: &Fixture| {
        let output = fixture.output();
        output.matches("tools.editor: can be set only").count()
    };
    let before = reports(&fixture);
    fs::write(
        fixture.project_file(),
        "# Again.\n[tools]\neditor = \"other\"\n",
    )
    .unwrap();
    fixture.settle();
    assert_eq!(reports(&fixture), before);

    // Fixing the file applies it and clears the problems.
    fs::write(fixture.project_file(), "[sample]\nlimit = 41\n").unwrap();
    fixture.pump_until("the corrected file", |fixture| fixture.limit() == 41);
    assert!(settings.problems().is_empty());
    assert!(
        fixture
            .output()
            .contains(&format!("Settings applied from {project}"))
    );

    // Removing the file returns to the user values and the defaults.
    fs::remove_file(fixture.project_file()).unwrap();
    fixture.pump_until("the removal", |fixture| fixture.limit() == 200);
}

#[test]
fn oversized_and_unreadable_files_are_rejected() {
    let mut fixture = Fixture::start(Some("[sample]\nlimit = 60\n"));
    let file = fixture.user_file().display().to_string();
    let mut large = String::from("[sample]\nlimit = 61\n");
    large.push_str(&"#".repeat(MAX_CONFIG_BYTES as usize));
    fs::write(fixture.user_file(), large).unwrap();
    fixture.pump_until("the large file", |fixture| {
        fixture.problems() == [format!("{file}: is larger than 1024 KiB")]
    });
    assert_eq!(fixture.limit(), 60);

    fs::remove_file(fixture.user_file()).unwrap();
    fs::create_dir(fixture.user_file()).unwrap();
    fixture.pump_until("the folder", |fixture| {
        let reason = format!("{file}: cannot be read: ");
        matches!(&fixture.problems()[..], [only] if only.starts_with(&reason))
    });
    assert_eq!(fixture.limit(), 60);
    assert_eq!(fixture.platform.settings().problems()[0].key, None);
}

#[test]
fn edits_to_the_files_apply_while_running() {
    let mut fixture = Fixture::start(None);
    fixture.open_project();
    fs::write(fixture.user_file(), "[sample]\nlimit = 11\n").unwrap();
    fixture.pump_until("the user file", |fixture| fixture.limit() == 11);
    assert_eq!(fixture.entry("sample.limit").source, SettingSource::User);

    // Editors often save by renaming a new file over the old one.
    let replacement = fixture.project().join(".retrowork/settings.toml.new");
    fs::write(&replacement, "[sample]\nlimit = 12\n").unwrap();
    fs::rename(&replacement, fixture.project_file()).unwrap();
    fixture.pump_until("the project file", |fixture| fixture.limit() == 12);
    assert_eq!(fixture.entry("sample.limit").source, SettingSource::Project);

    fs::write(fixture.project_file(), "[sample]\nlimit = 0\n").unwrap();
    fixture.pump_until("the rejection", |fixture| {
        !fixture.platform.settings().problems().is_empty()
    });
    assert_eq!(fixture.limit(), 12);

    fs::remove_file(fixture.project_file()).unwrap();
    fixture.pump_until("the removal", |fixture| fixture.limit() == 11);
    assert!(fixture.platform.settings().problems().is_empty());
}

#[test]
fn settings_that_need_a_restart_keep_their_start_up_value() {
    let mut fixture = Fixture::start(Some("[tools]\nprogram = \"first\"\n"));
    let program = |fixture: &Fixture| fixture.handles.borrow().program.as_ref().unwrap().get();
    assert_eq!(program(&fixture), "first");
    fs::write(fixture.user_file(), "[tools]\nprogram = \"second\"\n").unwrap();
    fixture.pump_until("the later value", |fixture| {
        fixture.entry("tools.program").pending == Some("second".into())
    });
    assert_eq!(program(&fixture), "first");
    let entry = fixture.entry("tools.program");
    assert_eq!(entry.value, "first".into());
    assert_eq!(entry.source, SettingSource::User);
}

#[test]
fn a_new_file_describes_every_setting_and_applies_when_it_is_edited() {
    let mut fixture = Fixture::start(None);
    let settings = fixture.platform.settings();
    let here = retrowork_platform::here();
    let ensure = |path: PathBuf, source| {
        let text = settings.template(source);
        EnsureFile { path, text }.answer(&here)
    };
    let file = fixture.user_file();
    fs::remove_dir(fixture.folder.path().join("config")).unwrap();
    ensure(file.clone(), SettingSource::User).unwrap();
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.starts_with("# RetroWork user settings."), "{text}");
    for part in [
        "# [sample]\n# Most results shown.\n# limit = 200\n",
        "# How hard to look.\n# One of \"fast\", \"thorough\".\n# mode = \"fast\"\n",
        "# [tools]\n# Program to start.\n# Takes effect after a restart.\n# program = \"tool\"\n# Editor to start.\n# For example \"ed\".\n# editor = \"vi\"\n",
        "# Do not put passwords, tokens or other secrets here.",
    ] {
        assert!(text.contains(part), "{part:?} in\n{text}");
    }
    // It changes nothing until a line is uncommented.
    fixture.settle();
    assert_eq!(fixture.problems(), Vec::<String>::new());
    assert_eq!(fixture.limit(), 200);
    fs::write(&file, "[sample]\nlimit = 3\n").unwrap();
    fixture.pump_until("the created file", |fixture| fixture.limit() == 3);
    ensure(file.clone(), SettingSource::User).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "[sample]\nlimit = 3\n");

    let text = settings.template(SettingSource::Project);
    assert!(text.starts_with("# RetroWork project settings"), "{text}");
    assert!(
        !text.contains("[tools]"),
        "user-only settings and those that need a restart are left out: {text}"
    );
    assert!(!text.contains(SETTING_RESTORE_DOCUMENTS), "{text}");

    fs::remove_dir_all(fixture.project()).unwrap();
    fs::write(fixture.project(), "not a folder").unwrap();
    assert!(ensure(fixture.project_file(), SettingSource::Project).is_err());
}

#[test]
fn a_value_written_by_the_application_applies_and_keeps_the_rest_of_the_file() {
    let mut fixture = Fixture::start(Some("# Mine.\n[sample] # half\nlimit = 3\n"));
    let settings = fixture.platform.settings();
    let mut set =
        |key: &str, value: &str| settings.set_user(key, &value, fixture.platform.shell_mut());
    set("sample.mode", "thorough").unwrap();
    // A section the file does not have yet.
    set("tools.editor", "emacs").unwrap();
    assert!(set("sample.mode", "slow").unwrap_err().contains("slow"));
    assert_eq!(
        set("sample.other", "x"),
        Err("unknown setting `sample.other`".into())
    );
    // They count before they are in the file.
    assert_eq!(fixture.entry("sample.mode").value, "thorough".into());
    assert_eq!(fixture.entry("tools.editor").source, SettingSource::User);
    fixture.expect_written(
        "# Mine.\n[sample] # half\nlimit = 3\nmode = \"thorough\"\n\n[tools]\neditor = \"emacs\"\n",
    );

    // A file with a mistake is not touched.
    for (text, reason) in [
        ("[sample\n", "cannot change"),
        ("[sample]\nspeed = 1\n", "sample.speed: unknown setting"),
    ] {
        let former = fixture.problems();
        fs::write(fixture.user_file(), text).unwrap();
        fixture.pump_until("the mistake", |fixture| fixture.problems() != former);
        let settings = fixture.platform.settings();
        let error = settings
            .set_user("sample.mode", &"fast", fixture.platform.shell_mut())
            .unwrap_err();
        assert!(error.contains(reason), "{error}");
        assert_eq!(fs::read_to_string(fixture.user_file()).unwrap(), text);
    }
}

#[test]
fn a_value_of_a_setting_that_was_replaced_counts_until_the_new_one_is_changed() {
    let mut fixture = Fixture::start(Some("[search]\ncareful = true\n\n[sample]\nlimit = 3\n"));
    assert_eq!(fixture.problems(), Vec::<String>::new());
    assert_eq!(fixture.entry("sample.mode").value, "thorough".into());
    let settings = fixture.platform.settings();
    let shell = fixture.platform.shell_mut();
    settings.set_user("sample.mode", &"fast", shell).unwrap();
    assert_eq!(fixture.entry("sample.mode").value, "fast".into());
    fixture.expect_written("[search]\n\n[sample]\nlimit = 3\nmode = \"fast\"\n");

    // The new one counts if a file has both, whichever is first.
    let both = "[sample]\nmode = \"fast\"\n\n[search]\ncareful = true\n";
    assert_eq!(
        Fixture::start(Some(both)).entry("sample.mode").value,
        "fast".into()
    );
}

#[test]
fn a_value_is_replaced_and_removed_where_it_stands() {
    for (text, changed, removed) in [
        (
            "# Mine.\n\n# About it.\n[sample]\n# Few.\nlimit = 3 # really\nmode = \"fast\"\n",
            "# Mine.\n\n# About it.\n[sample]\n# Few.\nlimit = 7 # really\nmode = \"fast\"\n",
            "# Mine.\n\n# About it.\n[sample]\n# Few.\nmode = \"fast\"\n",
        ),
        ("sample.limit = 3", "sample.limit = 7", ""),
        (
            "sample = { limit = 3, mode = \"fast\" }\n",
            "sample = { limit = 7, mode = \"fast\" }\n",
            "sample = { mode = \"fast\" }\n",
        ),
    ] {
        let mut fixture = Fixture::start(Some(text));
        assert!(fixture.entry("sample.limit").set_by_user);
        let settings = fixture.platform.settings();
        (settings.set_user("sample.limit", &7, fixture.platform.shell_mut())).unwrap();
        assert_eq!(fixture.limit(), 7);
        fixture.expect_written(changed);
        let settings = fixture.platform.settings();
        (settings.reset_user("sample.limit", fixture.platform.shell_mut())).unwrap();
        assert_eq!(fixture.limit(), 200);
        fixture.expect_written(removed);
        assert!(!fixture.entry("sample.limit").set_by_user);
    }
}

#[test]
fn registration_rejects_bad_definitions_and_leaves_nothing_behind() {
    fn rejects(
        definition: impl Fn(&mut ActivationContext<'_>) -> Result<(), ActivationError> + 'static,
    ) -> String {
        let platform = Platform::builder()
            .module(module("first", |cx| {
                cx.setting(SettingDefinition::new("shared.key", 1, "Taken."))
                    .map(drop)
            }))
            .module(module("second", definition))
            .build();
        assert_eq!(
            (platform.settings().entries().iter())
                .filter(|entry| entry.owner.as_str() == "second")
                .count(),
            0
        );
        match &platform.modules()[2].state {
            ModuleState::Rejected(reason) => reason.to_string(),
            other => panic!("second module is {other:?}"),
        }
    }
    for (key, reason) in [
        ("nosection", "is not `section.name`"),
        ("Upper.case", "is not `section.name`"),
        ("a.b.c", "is not `section.name`"),
        ("a.-b", "is not `section.name`"),
        ("shared.key", "setting `shared.key` is already registered"),
    ] {
        let rejected = rejects(move |cx| {
            cx.setting(SettingDefinition::new(key, 1, "Some."))
                .map(drop)
        });
        assert!(rejected.contains(reason), "{key}: {rejected}");
    }
    let rejected = rejects(|cx| cx.setting(SettingDefinition::new("a.b", 1, " ")).map(drop));
    assert!(rejected.contains("has no description"), "{rejected}");
    let rejected = rejects(|cx| {
        cx.setting(SettingDefinition::new("a.b", (), "Nothing."))
            .map(drop)
    });
    assert!(rejected.contains("is not a TOML value"), "{rejected}");
    let rejected = rejects(|cx| {
        cx.setting(
            SettingDefinition::new("a.b", 0, "Positive.").check(|value| {
                if *value > 0 {
                    Ok(())
                } else {
                    Err("must be positive".into())
                }
            }),
        )
        .map(drop)
    });
    assert!(
        rejected.contains("is refused: must be positive"),
        "{rejected}"
    );
    let rejected = rejects(|cx| {
        cx.setting(SettingDefinition::new("a.b", 1, "Once."))?;
        cx.setting(SettingDefinition::new("a.b", 1, "Twice."))
            .map(drop)
    });
    assert!(rejected.contains("duplicate"), "{rejected}");
    // A module that fails after registering leaves no setting behind.
    let rejected = rejects(|cx| {
        cx.setting(SettingDefinition::new("a.b", 1, "Kept only on success."))?;
        Err(ActivationError::new("later failure"))
    });
    assert!(rejected.contains("later failure"), "{rejected}");
}

#[test]
fn restore_documents_off_opens_no_saved_documents() {
    let folder = tempfile::tempdir().unwrap();
    let store = StateStore::new(
        retrowork_platform::here().files(),
        folder.path().join("state.json"),
    );
    let mut saved = PersistedState {
        schema: STATE_SCHEMA_VERSION,
        ..PersistedState::default()
    };
    saved.tabs.documents.push(PersistedDocument {
        kind: "missing.kind".into(),
        resource: "r".into(),
        opened_paths: vec![],
        state: None,
    });
    store.save(&saved).unwrap();
    let user = folder.path().join("settings.toml");

    let platform = Platform::builder()
        .state_file(folder.path().join("state.json"))
        .user_settings(&user)
        .build();
    assert!(
        platform
            .shell()
            .output()
            .lines()
            .iter()
            .any(|line| line.text.contains("missing.kind"))
    );

    fs::write(&user, "[workbench]\nrestore-documents = false\n").unwrap();
    let platform = Platform::builder()
        .state_file(folder.path().join("state.json"))
        .user_settings(&user)
        .build();
    assert!(
        !platform
            .shell()
            .output()
            .lines()
            .iter()
            .any(|line| line.text.contains("missing.kind"))
    );
    let trace = platform.shell().trace().since(0);
    assert!(
        trace
            .iter()
            .any(|event| event.kind == "state.documents_skipped")
    );
    assert_eq!(
        (platform.settings().entries().into_iter())
            .find(|entry| entry.key == SETTING_RESTORE_DOCUMENTS)
            .map(|entry| (entry.value, entry.source)),
        Some((false.into(), SettingSource::User))
    );
}

#[test]
fn a_relative_user_file_is_watched_by_its_absolute_path() {
    let platform = Platform::builder()
        .user_settings(Path::new("relative/settings.toml"))
        .build();
    let file = platform.settings().file(SettingSource::User).unwrap();
    assert!(file.is_absolute() && file.ends_with("relative/settings.toml"));
}

impl Fixture {
    /// Pumps until no completion arrives for a while and returns how many
    /// rounds that took. Fails if work never stops.
    fn settle(&mut self) -> usize {
        for round in 0..20 {
            if !self.platform.wait(Duration::from_millis(300)) {
                return round;
            }
            self.platform.pump();
        }
        panic!("settings reads never stopped");
    }

    fn applied(&self) -> usize {
        (self.platform.shell().trace().since(0).iter())
            .filter(|event| event.kind == "settings.applied")
            .count()
    }
}

#[test]
fn reading_a_changed_file_causes_no_further_reads() {
    let mut fixture = Fixture::start(None);
    fs::write(fixture.user_file(), "[sample]\nlimit = 21\n").unwrap();
    fixture.pump_until("the edit", |fixture| fixture.limit() == 21);
    fixture.settle();
    let applied = fixture.applied();
    let revision = fixture.platform.settings().revision();
    // Somebody opens the file, which is no change.
    fs::read_to_string(fixture.user_file()).unwrap();
    assert_eq!(fixture.settle(), 0, "reading counted as a change");
    assert_eq!(fixture.applied(), applied);
    assert_eq!(fixture.platform.settings().revision(), revision);
    assert_eq!(fixture.limit(), 21);
}

#[test]
fn folders_created_or_recreated_while_running_are_followed() {
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir(folder.path().join("project")).unwrap();
    let mut fixture = Fixture::launch(folder);
    let config = fixture.folder.path().join("config");

    // A fresh profile: the folder and the file appear while running.
    fs::create_dir_all(config.join("unused")).unwrap();
    fs::write(fixture.user_file(), "[sample]\nlimit = 31\n").unwrap();
    fixture.pump_until("the new user folder", |fixture| fixture.limit() == 31);
    fs::remove_dir_all(&config).unwrap();
    fixture.pump_until("the removed user folder", |fixture| fixture.limit() == 200);
    fs::create_dir(&config).unwrap();
    fs::write(fixture.user_file(), "[sample]\nlimit = 32\n").unwrap();
    fixture.pump_until("the recreated user folder", |fixture| fixture.limit() == 32);

    // The project has no `.retrowork` folder yet.
    fixture.open_project();
    let retrowork = fixture.project().join(".retrowork");
    fs::create_dir(&retrowork).unwrap();
    fs::write(fixture.project_file(), "[sample]\nlimit = 33\n").unwrap();
    fixture.pump_until("the new project folder", |fixture| fixture.limit() == 33);
    fs::remove_dir_all(&retrowork).unwrap();
    fixture.pump_until("the removed project folder", |fixture| {
        fixture.limit() == 32
    });
    fs::create_dir(&retrowork).unwrap();
    fs::write(fixture.project_file(), "[sample]\nlimit = 34\n").unwrap();
    fixture.pump_until("the recreated project folder", |fixture| {
        fixture.limit() == 34
    });
    assert_eq!(fixture.entry("sample.limit").source, SettingSource::Project);
}

#[test]
fn a_save_while_the_inbox_is_full_is_applied_once_it_drains() {
    let mut fixture = Fixture::start(None);
    fixture.fill_inbox();
    fs::write(fixture.user_file(), "[sample]\nlimit = 41\n").unwrap();
    // Let the watcher see the save while there is no room.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(fixture.limit(), 200);
    fixture.pump_until("the save", |fixture| fixture.limit() == 41);
}

#[test]
fn settings_that_need_a_restart_take_effect_at_the_next_start_and_not_from_projects() {
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir_all(folder.path().join("config")).unwrap();
    fs::create_dir_all(folder.path().join("project/.retrowork")).unwrap();
    let project_text = "[tools]\nprogram = \"from-project\"\n";
    fs::write(
        folder.path().join("project/.retrowork/settings.toml"),
        project_text,
    )
    .unwrap();
    let program = |fixture: &Fixture| fixture.handles.borrow().program.as_ref().unwrap().get();
    let rejected = |fixture: &mut Fixture| {
        fixture.open_project();
        fixture.pump_until("the project file", |fixture| !fixture.problems().is_empty());
        let problems = fixture.platform.settings().problems();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(problems[0].file, fixture.project_file());
        assert_eq!(problems[0].key.as_deref(), Some("tools.program"));
        assert!(
            problems[0].reason.contains("needs a restart"),
            "{}",
            problems[0]
        );
    };

    let mut first = Fixture::launch(folder);
    rejected(&mut first);
    assert_eq!(program(&first), "tool");
    fs::write(first.user_file(), "[tools]\nprogram = \"second\"\n").unwrap();
    first.pump_until("the later value", |first| {
        first.entry("tools.program").pending == Some("second".into())
    });
    assert_eq!(program(&first), "tool");

    let Fixture {
        folder, platform, ..
    } = first;
    drop(platform);
    let mut second = Fixture::launch(folder);
    rejected(&mut second);
    assert_eq!(program(&second), "second");
    let entry = second.entry("tools.program");
    assert_eq!((entry.source, entry.pending), (SettingSource::User, None));
}

fn watch_keymap() -> TestModule {
    module("watch-keymap", |cx| {
        cx.require_service::<retrowork_platform::Settings>()?
            .watch_user_file("keymap.toml")
            .expect("configured user directory");
        Ok(())
    })
}

/// Waits until the platform has this text of a user file.
fn wait_for_text(platform: &mut Platform, file: &Path, text: Option<&str>) {
    let settings = platform.settings();
    let expected = text.map(|text| Ok(text.to_owned()));
    let deadline = Instant::now() + Duration::from_secs(10);
    while settings.user_files().text(file) != expected {
        assert!(Instant::now() < deadline, "{text:?} did not arrive");
        platform.wait(Duration::from_millis(50));
        platform.pump();
    }
}

fn replace_link(link: &Path, target: impl AsRef<Path>) {
    let replacement = link.with_extension("replacement");
    std::os::unix::fs::symlink(target, &replacement).unwrap();
    fs::rename(replacement, link).unwrap();
}

#[test]
fn watched_user_file_follows_replaced_links_and_recreated_targets() {
    let folder = tempfile::tempdir().unwrap();
    let config = folder.path().join("config");
    let dotfiles = folder.path().join("dotfiles");
    let other = folder.path().join("other");
    for directory in [&config, &dotfiles, &other] {
        fs::create_dir(directory).unwrap();
    }
    let keymap = config.join("keymap.toml");
    let first = dotfiles.join("first.toml");
    let second = dotfiles.join("second.toml");
    let next = other.join("next.toml");
    fs::write(&first, "# first").unwrap();
    fs::write(&second, "# second").unwrap();
    replace_link(&keymap, "../dotfiles/first.toml");
    let mut platform = Platform::builder()
        .user_settings(config.join("settings.toml"))
        .module(watch_keymap())
        .build();

    wait_for_text(&mut platform, &keymap, Some("# first"));
    let save = dotfiles.join("saving");
    fs::write(&save, "# updated").unwrap();
    fs::rename(&save, &first).unwrap();
    wait_for_text(&mut platform, &keymap, Some("# updated"));

    replace_link(&keymap, &second);
    wait_for_text(&mut platform, &keymap, Some("# second"));
    fs::write(&second, "# second edited").unwrap();
    wait_for_text(&mut platform, &keymap, Some("# second edited"));

    replace_link(&keymap, "../other/next.toml");
    wait_for_text(&mut platform, &keymap, None);
    fs::write(&next, "# reappeared").unwrap();
    wait_for_text(&mut platform, &keymap, Some("# reappeared"));
}

#[test]
fn a_watched_user_folder_tells_of_each_file_in_it() {
    let folder = tempfile::tempdir().unwrap();
    let watch = module("watch-themes", |cx| {
        cx.require_service::<retrowork_platform::Settings>()?
            .watch_user_folder("themes", "json")
            .expect("configured user directory");
        Ok(())
    });
    let mut platform = Platform::builder()
        .user_settings(folder.path().join("settings.toml"))
        .module(watch)
        .build();
    let themes = folder.path().join("themes");
    let file = themes.join("evening.json");
    let names = |platform: &Platform| {
        let files = platform.settings().user_files().in_folder(&themes);
        files.into_iter().map(|(path, _)| path).collect::<Vec<_>>()
    };
    fs::create_dir(&themes).unwrap();
    fs::write(themes.join("notes.txt"), "no theme").unwrap();
    fs::write(&file, "{}").unwrap();
    wait_for_text(&mut platform, &file, Some("{}"));
    assert_eq!(names(&platform), [file.as_path()]);
    fs::remove_file(&file).unwrap();
    wait_for_text(&mut platform, &file, None);
    assert_eq!(names(&platform), [] as [PathBuf; 0]);
}

#[test]
fn watched_user_file_follows_a_switched_profile_directory() {
    let folder = tempfile::tempdir().unwrap();
    let profiles = folder.path().join("profiles");
    let first = profiles.join("a");
    let second = profiles.join("b");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir(&second).unwrap();
    fs::write(first.join("keys.toml"), "# profile A").unwrap();
    let next = second.join("keys.toml");
    fs::write(&next, "# profile B").unwrap();
    let current = profiles.join("current");
    replace_link(&current, "a");
    let keymap = folder.path().join("keymap.toml");
    replace_link(&keymap, current.join("keys.toml"));
    let mut platform = Platform::builder()
        .user_settings(folder.path().join("settings.toml"))
        .module(watch_keymap())
        .build();

    wait_for_text(&mut platform, &keymap, Some("# profile A"));
    replace_link(&current, "b");
    wait_for_text(&mut platform, &keymap, Some("# profile B"));
    fs::write(&next, "# profile B edited").unwrap();
    wait_for_text(&mut platform, &keymap, Some("# profile B edited"));
}

#[test]
fn user_settings_reload_through_a_linked_config_directory_without_a_keymap() {
    let folder = tempfile::tempdir().unwrap();
    let real = folder.path().join("dotfiles");
    fs::create_dir(&real).unwrap();
    let config = folder.path().join("config");
    replace_link(&config, &real);
    let (sample, handles) = sample();
    let platform = Platform::builder()
        .user_settings(config.join("settings.toml"))
        .module(sample)
        .module(watch_keymap())
        .build();
    let mut fixture = Fixture {
        folder,
        platform,
        handles,
    };
    assert!(!config.join("keymap.toml").exists());
    fs::write(fixture.user_file(), "[sample]\nlimit = 37\n").unwrap();
    fixture.pump_until("the settings edit through the config link", |fixture| {
        fixture.limit() == 37
    });
}

#[test]
fn a_fifo_as_settings_file_does_not_block_start_up() {
    let folder = tempfile::tempdir().unwrap();
    let fifo = folder.path().join("settings.toml");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o600),
        0,
    )
    .unwrap();
    let (sender, receiver) = mpsc::channel();
    let started = fifo.clone();
    std::thread::spawn(move || {
        let platform = Platform::builder().user_settings(&started).build();
        let restore = (platform.settings().entries().into_iter())
            .find(|entry| entry.key == SETTING_RESTORE_DOCUMENTS)
            .map(|entry| entry.source);
        let _ = sender.send((platform.settings().problems(), restore));
    });
    let (problems, restore) = receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("start-up returned");
    assert_eq!(restore, Some(SettingSource::Default));
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(
        problems[0].to_string(),
        format!(
            "{}: cannot be read: it is not a regular file",
            fifo.display()
        )
    );
}

#[test]
fn edits_made_just_after_start_or_a_project_switch_are_applied() {
    // Start-up has placed the watches when it returns.
    let mut fixture = Fixture::start(None);
    fs::write(fixture.user_file(), "[sample]\nlimit = 51\n").unwrap();
    fixture.pump_until("the edit after start-up", |fixture| fixture.limit() == 51);

    fixture.open_project();
    fs::write(fixture.project_file(), "[sample]\nlimit = 52\n").unwrap();
    fixture.pump_until("the edit after the switch", |fixture| fixture.limit() == 52);

    // The user file stays watched across switches.
    fs::write(fixture.user_file(), "[sample]\nlimit = 53\n").unwrap();
    let settings = fixture.platform.settings();
    settings.set_project(None);
    fixture.pump_until("the user edit around a switch", |fixture| {
        fixture.limit() == 53
    });
    fixture.open_project();
    fixture.settle();
    fs::remove_file(fixture.project_file()).unwrap();
    fs::write(fixture.user_file(), "[sample]\nlimit = 54\n").unwrap();
    fixture.pump_until("the user edit after a switch", |fixture| {
        fixture.limit() == 54
    });
}

#[test]
fn changing_watches_while_the_inbox_is_full_does_not_wait_for_it() {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut fixture = Fixture::start(None);
        fixture.fill_inbox();
        fs::write(fixture.user_file(), "[sample]\nlimit = 61\n").unwrap();
        // Let the watcher see the save and leave its read waiting for room.
        std::thread::sleep(Duration::from_millis(500));
        fixture.open_project();
        let _ = sender.send("watches changed");
        fixture.pump_until("the save", |fixture| fixture.limit() == 61);
        let _ = sender.send("save applied");
    });
    for step in ["watches changed", "save applied"] {
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(15)),
            Ok(step),
            "waited for: {step}"
        );
    }
}

/// A platform whose user file is in memory, and refuses or holds what a guard says.
struct Kept {
    files: Guarded,
    platform: Platform,
}

const USER_FILE: &str = "/config/settings.toml";

impl Kept {
    fn start(text: &str) -> Self {
        let memory = Memory::new();
        memory.create_dir_all(Path::new("/config")).unwrap();
        memory.write(Path::new(USER_FILE), text.as_bytes()).unwrap();
        let files = Guarded::new(Arc::new(memory), |_, _| Ok(()));
        let platform = Platform::builder()
            .module(sample().0)
            .files(Arc::new(files.clone()))
            .user_settings(USER_FILE)
            .build();
        Self { files, platform }
    }

    fn set(&mut self, limit: u32) {
        let settings = self.platform.settings();
        (settings.set_user("sample.limit", &limit, self.platform.shell_mut())).unwrap();
        assert_eq!(self.limit(), Some(limit.into()));
    }

    fn limit(&self) -> Option<toml::Value> {
        let entries = self.platform.settings().entries();
        let entry = entries
            .into_iter()
            .find(|entry| entry.key == "sample.limit");
        entry.map(|entry| entry.value)
    }

    fn text(&self) -> String {
        self.files.read_to_string(Path::new(USER_FILE)).unwrap()
    }

    fn pump_until(&mut self, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(self) {
            assert!(Instant::now() < deadline, "{}", output(&self.platform));
            self.platform.wait(Duration::from_millis(50));
            self.platform.pump();
        }
    }
}

/// Whether it is the last step of writing the user file.
fn is_written(access: Access, path: &Path) -> bool {
    access == Access::Change && path == Path::new(USER_FILE)
}

#[test]
fn a_change_is_made_again_in_the_text_that_another_program_has_written() {
    let mut kept = Kept::start("[sample]\nlimit = 3\n");
    let paused = kept.files.pause(is_written);
    kept.set(7);
    kept.set(8);
    paused.wait(Duration::from_secs(10));
    // The other program removes the value and adds one of its own, before the write fails.
    let theirs = "# Theirs.\n[sample]\nmode = \"thorough\"\n";
    kept.files
        .write(Path::new(USER_FILE), theirs.as_bytes())
        .unwrap();
    paused.fail(std::io::Error::other("too late"));
    kept.pump_until(|kept| kept.text() == format!("{theirs}limit = 8\n"));
    assert_eq!(kept.limit(), Some(8.into()));
    assert!(!output(&kept.platform).contains("Cannot change"));
}

#[test]
fn a_change_that_cannot_be_written_is_told_and_taken_back() {
    let mut kept = Kept::start("[sample]\nlimit = 3\n");
    kept.files
        .set_guard(|access, path| match is_written(access, path) {
            true => Err(std::io::Error::other("no space left")),
            false => Ok(()),
        });
    kept.set(7);
    kept.pump_until(|kept| kept.limit() == Some(3.into()));
    let told = format!("Cannot change {USER_FILE}: no space left");
    assert!(output(&kept.platform).contains(&told));
    assert_eq!(kept.platform.shell().status(), told);

    // A later one works again.
    kept.files.set_guard(|_, _| Ok(()));
    kept.set(8);
    kept.pump_until(|kept| kept.text() == "[sample]\nlimit = 8\n");
}

#[test]
fn changes_right_before_the_window_closes_are_written() {
    let mut kept = Kept::start("[sample]\nlimit = 3\n");
    let paused = kept.files.pause(is_written);
    for limit in [4, 5, 6] {
        kept.set(limit);
    }
    paused.wait(Duration::from_secs(10));
    let shutdown = kept.platform.begin_shutdown().unwrap();
    drop(paused);
    shutdown.shutdown(Duration::from_secs(10)).unwrap();
    assert_eq!(kept.text(), "[sample]\nlimit = 6\n");
}

#[test]
fn a_last_change_that_cannot_be_written_is_told_at_the_end() {
    let mut kept = Kept::start("[sample]\nlimit = 3\n");
    let paused = kept.files.pause(is_written);
    kept.set(4);
    paused.wait(Duration::from_secs(10));
    let shutdown = kept.platform.begin_shutdown().unwrap();
    paused.fail(std::io::Error::other("no space left"));
    let told = shutdown.shutdown(Duration::from_secs(10)).unwrap_err();
    assert_eq!(told, format!("Cannot change {USER_FILE}: no space left"));
}
