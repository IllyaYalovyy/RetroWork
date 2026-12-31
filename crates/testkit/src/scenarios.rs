//! User workflows of the demo application, written against the [`Ui`]
//! driver interface.
//!
//! Each scenario is one value, `SCENARIO`, in a module of its own that is
//! named after the scenario and also holds its steps. The value names the
//! packages it checks, what the application starts with, the steps and, for a
//! native run, the checkpoints the run must record. [`scenario_modules!`](crate::scenario_modules)
//! lists these modules by tier: [`HEADLESS`], [`NATIVE`] and the tests of the
//! headless suite are expanded from it. A headless scenario runs against
//! GPUI's test platform, a native one against the real executable with X11
//! input; none runs in both. The other modules hold steps that several
//! scenarios and tests share. No scenario or test uses the steps in the module of
//! another scenario, so a change to that module can break only its own.
//!
//! Each scenario starts from a freshly started application. It has no saved
//! state unless its start provides one.

use std::{path::Path, time::Duration};

use retrowork_platform::{DockLayout, ViewLocation};
use retrowork_workbench::semantics::{Rect, UiSnapshot};

use crate::{
    driver::{FileChange, Outcome, Ui},
    e2e::Restarts,
};

mod docks;
mod editing;
mod finder;
mod follow;
mod palette;
mod panes;
mod projects;
mod rust;

mod cargo_configuration_and_test_results;
mod command_error_is_visible;
mod contributed_controls_reach_their_commands;
mod debug_rust;
mod declarative_package_contributions;
mod dock_layout_controls;
mod editable_git_change_review;
mod editor_groups;
mod external_terminal;
mod filter_by_keyboard;
mod installed_application;
mod keyboard_shortcuts;
mod menu_by_pointer;
mod native_plugin_view;
mod project_text_search;
mod projects_on_another_computer;
mod record_detail;
mod rust_analyzer_diagnostics_and_navigation;
mod session_restore_across_restart;
mod settings_precedence_and_live_reload;
mod tabs_and_panels_switch;
mod toolbar_and_shortcut_run_plugin_command;
mod tree_selection_opens_log;

pub use docks::*;
pub use editing::*;
pub use finder::*;
pub use palette::*;
pub use projects::*;
pub use rust::*;

pub use editable_git_change_review::seed_git;
pub use external_terminal::seed_terminal;
pub use projects_on_another_computer::{end_computer, seed_computer};

/// Passes the scenario modules, by tier, to the macro `$then` as
/// `headless: a, b; native: c, d;`. Native scenarios are listed in the order
/// the native runner lists them and deals them to its workers.
///
/// This is the registry of scenarios. [`HEADLESS`](crate::scenarios::HEADLESS),
/// [`NATIVE`](crate::scenarios::NATIVE) and the headless test suite expand
/// it, so a scenario module added here runs in its tier and nowhere else.
#[macro_export]
macro_rules! scenario_modules {
    ($then:ident) => {
        $then! {
            headless:
                keyboard_shortcuts,
                external_terminal,
                native_plugin_view,
                tree_selection_opens_log,
                tabs_and_panels_switch,
                menu_by_pointer,
                toolbar_and_shortcut_run_plugin_command,
                filter_by_keyboard,
                declarative_package_contributions,
                record_detail,
                command_error_is_visible,
                contributed_controls_reach_their_commands,
                dock_layout_controls,
                editor_groups;
            native:
                installed_application,
                editable_git_change_review,
                debug_rust,
                cargo_configuration_and_test_results,
                rust_analyzer_diagnostics_and_navigation,
                project_text_search,
                settings_precedence_and_live_reload,
                session_restore_across_restart,
                projects_on_another_computer;
        }
    };
}

/// Defines [`HEADLESS`] and [`NATIVE`] from the registry and checks at
/// compile time that each module is named after its scenario and that each
/// native scenario declares a checkpoint.
macro_rules! registry {
    (headless: $($headless:ident),+; native: $($native:ident),+;) => {
        /// The scenarios that run headless.
        pub const HEADLESS: &[&HeadlessScenario] = &[$(&$headless::SCENARIO),+];

        /// The scenarios that run natively, in the order the runner lists them.
        pub const NATIVE: &[&NativeScenario] = &[$(&$native::SCENARIO),+];

        $(const _: () = assert!(
            names_module(stringify!($headless), $headless::SCENARIO.name),
            "a scenario module must be named after its scenario",
        );)+
        $(const _: () = {
            assert!(
                names_module(stringify!($native), $native::SCENARIO.name),
                "a scenario module must be named after its scenario",
            );
            assert!(
                !$native::SCENARIO.checkpoints.is_empty(),
                "a native scenario must declare a checkpoint",
            );
        };)+
    };
}

crate::scenario_modules!(registry);

/// Whether `module` is `name` with each hyphen written as an underscore.
const fn names_module(module: &str, name: &str) -> bool {
    let (module, name) = (module.as_bytes(), name.as_bytes());
    if module.len() != name.len() {
        return false;
    }
    let mut index = 0;
    while index < name.len() {
        let wanted = if name[index] == b'-' {
            b'_'
        } else {
            name[index]
        };
        if module[index] != wanted {
            return false;
        }
        index += 1;
    }
    true
}

/// The packages that every scenario goes through, so none of them names these.
pub const IN_EVERY_SCENARIO: &[&str] = &[
    "retrowork-demo",
    "retrowork-host",
    "retrowork-platform",
    "retrowork-workbench",
];

/// Steps a scenario performs in one running application, checking what its
/// window shows.
pub type Steps = fn(&mut Ui<'_>) -> Outcome;

/// A user workflow that runs against GPUI's headless test platform.
pub struct HeadlessScenario {
    /// Stable name, used in reports. Its module and its test have this name
    /// with underscores for hyphens.
    pub name: &'static str,
    /// What the scenario proves.
    pub proves: &'static str,
    /// The packages that the scenario uses, besides
    /// [`IN_EVERY_SCENARIO`]. The quick check runs the scenario when one of them
    /// changed.
    pub crates: &'static [&'static str],
    /// What the application starts with.
    pub start: HeadlessStart,
    /// The workflow.
    pub steps: Steps,
}

/// What the application of a headless scenario starts with.
pub enum HeadlessStart {
    /// The demo application with the sample packages and no saved state.
    Samples,
    /// The demo application without samples, reading its settings from a
    /// private folder that the steps can change.
    Settings,
    /// The demo application with its state and settings in a private
    /// folder, whose folder chooser offers the editor groups fixture.
    EditorGroups,
    /// Only the workbench, editor and Projects modules, with the project
    /// that [`seed_terminal`] creates open.
    TerminalProject,
}

/// A user workflow that runs against the real executable with
/// operating-system input.
pub struct NativeScenario {
    /// Stable name, used on the command line, in reports and for its
    /// evidence folder. Its module has this name with underscores for
    /// hyphens.
    pub name: &'static str,
    /// What the scenario proves.
    pub proves: &'static str,
    /// The packages that the scenario uses, besides
    /// [`IN_EVERY_SCENARIO`]. The quick check runs the scenario when one of them
    /// changed.
    pub crates: &'static [&'static str],
    /// How the runner starts the application and performs the workflow.
    pub run: NativeRun,
    /// The checkpoints a passing run must record, which reviewers inspect,
    /// in the order the run records them. When the export has no room for
    /// the whole scenario, the last one stands for it.
    pub checkpoints: &'static [&'static str],
}

/// How the native runner starts the application of a scenario.
pub enum NativeRun {
    /// Starts it once with a new state directory and performs the steps.
    Fresh(Steps),
    /// Starts it once with the project that [`seed_git`] creates open from a
    /// saved session.
    GitProject(Steps),
    /// Starts it once with `fixtures/debug-rust` open from a saved session
    /// and a bottom dock tall enough for every problem of the fixture.
    DebugProject(Steps),
    /// Starts it once for projects on the computer that [`seed_computer`] creates.
    OtherComputer(Steps),
    /// The steps start the application, exit it and start it again
    /// themselves.
    Restarts(fn(&mut Restarts<'_>) -> Outcome),
    /// Installs the release build with the install script, performs
    /// `bundled` in it with the packages it ships, then `external` with
    /// separately located example packages. A full native run leaves this
    /// scenario out; it runs on its own when asked for.
    Installed {
        /// The steps with the bundled packages.
        bundled: Steps,
        /// The steps with the example packages.
        external: Steps,
    },
}

impl NativeScenario {
    /// Whether this is the installed application, which runs on its own.
    pub fn is_installed(&self) -> bool {
        matches!(self.run, NativeRun::Installed { .. })
    }
}

/// Tests of the headless suite that are no scenarios: one module of its folder.
pub struct HeadlessTests {
    /// The name of the module, and of its file without the ending.
    pub module: &'static str,
    /// The packages that the tests use, as in a scenario.
    pub crates: &'static [&'static str],
}

/// The modules of the headless suite that hold tests of their own. One that is
/// missing here runs for every change.
pub const HEADLESS_TESTS: &[HeadlessTests] = &[
    HeadlessTests {
        module: "comments",
        crates: &[
            "retrowork-assistant",
            "retrowork-comments",
            "retrowork-comments-view",
            "retrowork-editor",
            "retrowork-git",
            "retrowork-projects",
            "retrowork-suggestions",
        ],
    },
    HeadlessTests {
        module: "editing",
        crates: &["retrowork-editor"],
    },
    HeadlessTests {
        module: "forms",
        crates: &["retrowork-cargo", "retrowork-projects", "retrowork-rust"],
    },
    HeadlessTests {
        module: "language",
        crates: &[
            "retrowork-assistant",
            "retrowork-cargo",
            "retrowork-editor",
            "retrowork-git",
            "retrowork-language-server",
            "retrowork-line-tests",
            "retrowork-projects",
            "retrowork-rust",
            "retrowork-suggestions",
            "retrowork-test-writer",
        ],
    },
    HeadlessTests {
        module: "menus",
        crates: &["retrowork-editor", "retrowork-logs", "retrowork-projects"],
    },
    HeadlessTests {
        module: "output",
        crates: &["retrowork-editor"],
    },
    HeadlessTests {
        module: "palette",
        crates: &["retrowork-editor", "retrowork-logs"],
    },
    HeadlessTests {
        module: "problems",
        crates: &["retrowork-editor", "retrowork-projects"],
    },
    HeadlessTests {
        module: "recovery",
        crates: &[
            "retrowork-editor",
            "retrowork-language-server",
            "retrowork-logs",
            "retrowork-log-stats",
            "retrowork-projects",
        ],
    },
    HeadlessTests {
        module: "review",
        crates: &["retrowork-editor", "retrowork-git", "retrowork-projects"],
    },
    HeadlessTests {
        module: "search",
        crates: &[
            "retrowork-editor",
            "retrowork-file-finder",
            "retrowork-ninja",
            "retrowork-projects",
        ],
    },
    HeadlessTests {
        module: "sidebar",
        crates: &[
            "retrowork-editor",
            "retrowork-git",
            "retrowork-language-server",
            "retrowork-local-history",
            "retrowork-projects",
        ],
    },
    HeadlessTests {
        module: "status",
        crates: &["retrowork-editor", "retrowork-log-stats"],
    },
    HeadlessTests {
        module: "tabs",
        crates: &[
            "retrowork-editor",
            "retrowork-git",
            "retrowork-language-server",
            "retrowork-projects",
        ],
    },
    HeadlessTests {
        module: "terminal",
        crates: &[
            "retrowork-editor",
            "retrowork-projects",
            "retrowork-terminal",
            "retrowork-terminal-view",
        ],
    },
    HeadlessTests {
        module: "views",
        crates: &["retrowork-editor", "retrowork-logs"],
    },
];

/// What the ids of views, documents, commands and settings begin with, and the packages that
/// provide them. The longest beginning counts.
const PROVIDED: &[(&str, &[&str])] = &[
    ("assistant", &["retrowork-assistant"]),
    ("cargo", &["retrowork-cargo"]),
    (
        "comments",
        &["retrowork-comments", "retrowork-comments-view"],
    ),
    ("devcontainer", &["retrowork-remote"]),
    ("editor", &["retrowork-editor"]),
    ("file-finder", &["retrowork-file-finder"]),
    ("finder", &["retrowork-file-finder"]),
    ("git", &["retrowork-git"]),
    ("language-server", &["retrowork-language-server"]),
    ("line-tests", &["retrowork-line-tests"]),
    ("local-history", &["retrowork-local-history"]),
    ("logs", &["retrowork-logs"]),
    ("logstats", &["retrowork-log-stats"]),
    ("projects", &["retrowork-projects"]),
    ("projects.reload", &["retrowork-editor"]),
    ("projects.save", &["retrowork-editor"]),
    ("projects.save-all", &["retrowork-editor"]),
    ("projects.save-as", &["retrowork-editor"]),
    ("projects.source", &["retrowork-editor"]),
    ("remote", &["retrowork-remote"]),
    ("rust", &["retrowork-rust"]),
    ("suggestions", &["retrowork-suggestions"]),
    (
        "terminal",
        &["retrowork-terminal", "retrowork-terminal-view"],
    ),
    ("test-writer", &["retrowork-test-writer"]),
];

/// The packages that provide what `id` names: a command, or an element of the window whose
/// id has that of a view, a document or a setting in it.
pub fn providers(id: &str) -> &'static [&'static str] {
    // What follows is data, such as the name of a file.
    let id = id.split(".node.").next().unwrap_or(id);
    let id = id.split([':', '/', ' ']).next().unwrap_or(id);
    let begins = |rest: &str, provided: &str| {
        (rest.strip_prefix(provided)).is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    };
    let mut rest = Some(id);
    while let Some(part) = rest {
        let found = (PROVIDED.iter())
            .filter(|(provided, _)| begins(part, provided))
            .max_by_key(|(provided, _)| provided.len());
        if let Some((_, packages)) = found {
            return packages;
        }
        rest = part.split_once('.').map(|(_, rest)| rest);
    }
    &[]
}

/// The packages that the headless test `test` names, as a scenario or by its module.
pub fn named_by_headless(test: &str) -> Option<&'static [&'static str]> {
    let (module, _) = test.split_once("::").unwrap_or((test, ""));
    let scenario = (HEADLESS.iter()).find(|scenario| names_module(module, scenario.name));
    let tests = HEADLESS_TESTS.iter().find(|tests| tests.module == module);
    (scenario.map(|scenario| scenario.crates)).or_else(|| tests.map(|tests| tests.crates))
}

/// The headless scenario named `name`.
pub fn headless(name: &str) -> Option<&'static HeadlessScenario> {
    HEADLESS
        .iter()
        .copied()
        .find(|scenario| scenario.name == name)
}

/// The native scenario named `name`.
pub fn native(name: &str) -> Option<&'static NativeScenario> {
    NATIVE
        .iter()
        .copied()
        .find(|scenario| scenario.name == name)
}

/// The name of the scenario declared in the file at `path`, relative to the
/// workspace: its module file, or a file in its module's folder.
pub fn declared_in(path: &str) -> Option<&'static str> {
    let folder = file!().strip_suffix(".rs")?;
    let inside = Path::new(path).strip_prefix(folder).ok()?;
    let module = inside.components().next()?.as_os_str().to_str()?;
    let module = module.strip_suffix(".rs").unwrap_or(module);
    let headless = HEADLESS.iter().map(|scenario| scenario.name);
    let native = NATIVE.iter().map(|scenario| scenario.name);
    headless
        .chain(native)
        .find(|name| names_module(module, name))
}

/// Element id of `auth.log` in the Sources tree.
pub const SOURCE_AUTH: &str = "view.logs.sources.node.source:auth";

/// Element id of `api.log` in the Sources tree.
pub const SOURCE_API: &str = "view.logs.sources.node.source:api";

/// Element id of `kernel.log` in the Sources tree.
pub const SOURCE_KERNEL: &str = "view.logs.sources.node.source:kernel";

/// Element id of the `auth.log` document tab.
pub const TAB_AUTH: &str = "doc.tab.logs.source:auth";

/// Element id of the `api.log` document tab.
pub const TAB_API: &str = "doc.tab.logs.source:api";

/// Element id of the `kernel.log` document tab.
pub const TAB_KERNEL: &str = "doc.tab.logs.source:kernel";

/// Element id of the Output tab in the bottom dock.
pub const BOTTOM_OUTPUT: &str = "dock.bottom.tab.output";

/// Element id of the Record tab in the bottom dock.
pub const BOTTOM_RECORD: &str = "dock.bottom.tab.logs.record";

/// Element id of the Statistics tab in the bottom dock.
pub const BOTTOM_STATISTICS: &str = "dock.bottom.tab.logstats.statistics";

/// The id and label of the selected document tab of kind `kind`.
fn selected_document(ui: &mut Ui<'_>, kind: &str) -> Outcome<(String, String)> {
    let prefix = format!("doc.tab.{kind}:");
    let snapshot = ui.wait_for(&format!("a selected `{kind}` document"), |snapshot| {
        snapshot
            .with_prefix(&prefix)
            .iter()
            .any(|tab| tab.selected && !tab.id.ends_with(".close"))
    })?;
    let tab = snapshot
        .with_prefix(&prefix)
        .into_iter()
        .find(|tab| tab.selected && !tab.id.ends_with(".close"))
        .expect("the condition found it");
    Ok((tab.id.clone(), tab.label.clone()))
}

/// Waits until the label of tree item `id` starts with `part`, allowing for
/// Cargo to build.
fn expect_label(ui: &mut Ui<'_>, id: &str, part: &str) -> Outcome {
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.wait_for(&format!("`{id}` to start with {part:?}"), |snapshot| {
            snapshot
                .find(id)
                .is_some_and(|node| node.label.starts_with(part))
        })
        .map(drop)
    })
}

/// Opens `auth.log` and waits until it is shown.
fn open_auth(ui: &mut Ui<'_>) -> Outcome {
    ui.click(SOURCE_AUTH)?;
    ui.expect_selected(TAB_AUTH, true)?;
    ui.expect_text("doc.summary", "12 records")
}

/// Clicks item `item` of menu `menu`.
fn choose(ui: &mut Ui<'_>, menu: &str, item: &str) -> Outcome {
    ui.click(&format!("menu.{menu}"))?;
    ui.click(&format!("menu.{menu}.{item}"))?;
    ui.expect_absent(&format!("menu.{menu}.{item}"))
}

/// Choose the theme through View, checking that the menu handled the click.
pub fn choose_theme(ui: &mut Ui<'_>, id: &str) -> Outcome {
    ui.click("menu.view")?;
    ui.click("menu.view.theme")?;
    let mark = ui.trace_mark()?;
    ui.click(&format!("menu.view.theme.{id}"))?;
    ui.expect_absent("menu.view.theme")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("ui.activate", "menu.view.theme"),
            ("command.executed", "workbench.choose-theme"),
        ],
    )
}
