//! Tests of This Line: a bundled module with a pane that tells which tests run the
//! line at the caret, or the lines that are selected.
//!
//! To know that, the build tool builds the tests of a package with coverage once,
//! and then runs each of them by itself. This happens only if the user asks for it.
//! The pane keeps what it learned and goes on using it while the user edits: it
//! finds the lines of the text again that was built.
//!
//! The tests of the package itself are looked at first. Those of packages that use
//! it are many, and the user can ask for them as well.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

mod finder;
mod lines;
mod view;

use std::rc::Rc;

use retrowork_platform::{
    ActivationContext, ActivationError, CommandDefinition, CommandId, Dependency, MenuContext,
    MenuId, Module, ModuleManifest, ViewId, ViewLocation,
};
use retrowork_projects::{MENU_RUN, ProjectWorkspace};
use semver::Version;

use finder::Finder;
use view::TestsView;

/// Module id.
pub const MODULE_ID: &str = "retrowork.line-tests";
/// The tests that run the line at the caret.
pub const VIEW_TESTS: &str = "line-tests.tests";
/// Shows these tests, and looks for them if nothing is known about the package yet.
pub const COMMAND_SHOW: &str = "line-tests.show";
/// Runs these tests.
pub const COMMAND_RUN: &str = "line-tests.run";

const TITLE: &str = "Tests of This Line";

/// The Tests of This Line module. It depends on Projects.
pub struct LineTestsModule;

impl Module for LineTestsModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, TITLE, Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let workspace = cx.require_service::<ProjectWorkspace>()?;
        let finder = Rc::new(Finder::new(workspace, cx.host()));
        cx.provide(Rc::clone(&finder))?;
        cx.manage(finder.clone());
        let view = ViewId::literal(VIEW_TESTS);
        let tests = Rc::new(TestsView(Rc::clone(&finder)));
        cx.view(view.clone(), TITLE, ViewLocation::Bottom, 46, tests)?;
        cx.view_on_demand(&view)?;

        let show = CommandId::literal(COMMAND_SHOW);
        let (known, shown) = (Rc::clone(&finder), Rc::clone(&finder));
        cx.register_command(
            CommandDefinition::new(show.clone(), TITLE, move |cx| shown.show(cx))
                .available_when(move |shell, _, _| known.can_show(shell))
                .in_context_when_available(),
        )?;
        cx.command_keywords(&show, &["coverage", "covering", "which tests"])?;
        cx.key_binding("alt-shift-f5", show.clone(), None)?;
        let context = MenuContext::Editor;
        cx.context_menu_item(context, "line-tests", TITLE, show.clone(), None, 325)?;

        let run = CommandId::literal(COMMAND_RUN);
        let known = Rc::clone(&finder);
        let title = "Run Tests of This Line";
        cx.register_command(
            CommandDefinition::new(run.clone(), title, move |cx| finder.run(cx))
                .available_when(move |shell, _, _| known.can_run(shell)),
        )?;
        cx.command_keywords(&run, &["coverage", "covering"])?;
        cx.key_binding("ctrl-alt-v", run.clone(), None)?;
        let menu = || MenuId::literal(MENU_RUN);
        cx.menu_item(menu(), "line-tests", TITLE, show, None, 102)?;
        cx.menu_item(menu(), "run-line-tests", title, run, None, 103)
    }
}
