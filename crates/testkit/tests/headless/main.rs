//! Headless GPUI interaction tests.
//!
//! Tier: **headless GPUI**. The real `Workbench` view is laid out in a window
//! of GPUI's test platform. Input enters as platform events (pointer down/up
//! at coordinates, key down/up) and goes through GPUI's real hit testing,
//! focus handling and key dispatch. Nothing is drawn to a screen and there is
//! no operating system input here; `retrowork-e2e` covers that.
//!
//! Every headless scenario of the registry has a test here, named after its
//! module; the native ones run only in `retrowork-e2e`. The modules hold the
//! headless tests of their own, by feature. `HEADLESS_TESTS` in the registry says
//! which packages each of them checks. A module uses nothing of another one, so a
//! change to it can break only its own tests; what several need is in `window`.

use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use gpui::{
    AnyWindowHandle, AppContext as _, Bounds, Entity, KeyDownEvent, KeyUpEvent, Keystroke,
    Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ScrollDelta, ScrollEvent,
    TestAppContext, VisualTestContext, WindowBounds, WindowOptions, point, px, size,
};
use retrowork_demo::{Options, build_platform};
use retrowork_host::files::{Access, Guarded};
use retrowork_logs::LogsModule;
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandError, CommandId, Dependency,
    DesktopRequest, GutterMark, GutterShape, LineComment, LoadOutcome, MarkdownModel, MenuContext,
    MenuId, Module, ModuleManifest, NameKind, Platform, PlatformBuilder, Shell, SourceChoice,
    SourceChoiceEvent, SourceChoices, SourceLanguage, SourceLanguages, StateStore, Tone,
    TraceEvent, ViewContent, ViewEvent, ViewId, ViewLocation, ViewProvider, core::MENU_TOOLS,
};
use retrowork_testkit::{
    driver::{FileChange, Outcome, Ui, UiDriver},
    scenarios::{self, HeadlessStart, SOURCE_AUTH, TAB_API, TAB_AUTH},
};
use retrowork_workbench::{Workbench, open_workbench, semantics::UiSnapshot};

mod comments;
mod editing;
mod forms;
mod language;
mod menus;
mod output;
mod palette;
mod problems;
mod recovery;
mod review;
mod search;
mod sidebar;
mod status;
mod tabs;
mod terminal;
mod views;
mod window;

use window::*;

/// Defines one test for each headless scenario of the registry.
macro_rules! headless_tests {
    (headless: $($headless:ident),+; native: $($native:ident),+;) => {
        $(
            #[gpui::test]
            fn $headless(cx: &mut TestAppContext) {
                pass(stringify!($headless), cx);
            }
        )+
    };
}

retrowork_testkit::scenario_modules!(headless_tests);

/// Starts the application of the headless scenario in `module` as its start
/// says and performs its steps, failing the test when they fail.
fn pass(module: &str, cx: &mut TestAppContext) {
    let name = module.replace('_', "-");
    let scenario = scenarios::headless(&name).unwrap_or_else(|| panic!("no scenario `{name}`"));
    // The folder the application reads, kept until the steps finish.
    let (mut driver, _folder) = match scenario.start {
        HeadlessStart::Samples => {
            let packages = sample_packages();
            let mut driver = Headless::launch(cx, demo_platform(packages.path(), None));
            driver.files = Some(packages.path().to_owned());
            (driver, packages)
        }
        HeadlessStart::Settings => {
            let fixture = tempfile::tempdir().unwrap();
            let platform = build_platform(&Options {
                settings: Some(fixture.path().join("config/settings.toml")),
                ..Options::default()
            });
            let mut driver = Headless::launch(cx, platform);
            driver.files = Some(fixture.path().to_owned());
            (driver, fixture)
        }
        HeadlessStart::EditorGroups => {
            let folder = tempfile::tempdir().unwrap();
            (groups_window(cx, folder.path()), folder)
        }
        HeadlessStart::TerminalProject => {
            let fixture = tempfile::tempdir().unwrap();
            let mut driver = Headless::launch(cx, terminal_platform(fixture.path()));
            driver.files = Some(fixture.path().to_owned());
            (driver, fixture)
        }
    };
    if let Err(error) = (scenario.steps)(&mut Ui::new(&mut driver)) {
        panic!("scenario `{name}` failed: {error}");
    }
}

/// The workbench, editor and Projects modules with the terminal fixture that
/// [`scenarios::seed_terminal`] creates in `folder` open, and the settings in
/// `folder`.
fn terminal_platform(folder: &Path) -> Platform {
    scenarios::seed_terminal(folder, false).unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .user_settings(folder.join("config/settings.toml"))
        .build();
    let args = serde_json::json!({ "directory": folder.join("terminal-project") });
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_OPEN),
            Some(&args),
        )
        .unwrap();
    platform
}

/// A window of the application whose folder chooser offers the editor groups
/// fixture, copied to `fixtures/groups` in `folder`, which also holds the
/// state and settings.
fn groups_window(cx: &mut TestAppContext, folder: &Path) -> Headless {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects/groups");
    copy_dir(&fixture, &folder.join("fixtures/groups"));
    let platform = build_platform(&Options {
        state_dir: Some(folder.join("state")),
        settings: Some(folder.join("config/settings.toml")),
        ..Options::default()
    });
    let mut driver = Headless::launch(cx, platform);
    driver.files = Some(folder.to_owned());
    driver
}
