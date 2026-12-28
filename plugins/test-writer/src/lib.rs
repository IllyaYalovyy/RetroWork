//! Write Tests: a bundled module that has a language model write tests for the
//! function at the caret.
//!
//! The user sees a test only after it ran. It runs in a trial of the project,
//! with the texts that the editors have: nothing of the project changes, the
//! rest of the disk is read-only, and there is no network. So the list tells
//! which tests pass, which fail, and which are no use because they do not
//! compile. The user reads them and puts those that are good into the file.
//!
//! A test that fails can be right, because the function has a mistake.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

mod ask;
mod home;
mod test_code;
mod trying;
mod view;
mod writer;

use std::rc::Rc;

use retrowork_assistant::Assistant;
use retrowork_host::work::Works;
use retrowork_language_server::MENU_CODE;
use retrowork_platform::{
    ActivationContext, ActivationError, CommandDefinition, CommandError, CommandId, Dependency,
    MenuContext, MenuId, Module, ModuleManifest, ViewId, ViewLocation,
};
use retrowork_projects::ProjectWorkspace;
use semver::Version;

use home::FindHome;
use trying::TryTests;
use view::TestsView;
use writer::Writer;

/// Module id.
pub const MODULE_ID: &str = "retrowork.test-writer";
/// The tests that were written.
pub const VIEW_TESTS: &str = "test-writer.tests";
/// Has tests written for the function at the caret.
pub const COMMAND_WRITE: &str = "test-writer.write";

const TITLE: &str = "Write Tests";

/// The Write Tests module. It depends on the source editor, Assistant, Language
/// Servers, for the menu, and Projects.
pub struct TestWriterModule;

impl Module for TestWriterModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, TITLE, Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(retrowork_assistant::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(
                retrowork_language_server::MODULE_ID,
                "^0.1",
            ))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }

    fn works(&self, works: &mut Works) {
        works.add::<FindHome>().add::<TryTests>();
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let assistant = cx.require_service::<Assistant>()?;
        let workspace = cx.require_service::<ProjectWorkspace>()?;
        let writer = Rc::new(Writer::new(assistant, workspace, cx.inbox(), cx.host()));
        cx.provide(Rc::clone(&writer))?;
        cx.manage(writer.clone());
        cx.observe_documents(writer.clone());
        let view = ViewId::literal(VIEW_TESTS);
        let tests = Rc::new(TestsView(Rc::clone(&writer)));
        cx.view(view.clone(), "New Tests", ViewLocation::Bottom, 45, tests)?;
        cx.view_on_demand(&view)?;

        let write = CommandId::literal(COMMAND_WRITE);
        let known = Rc::clone(&writer);
        cx.register_command(
            CommandDefinition::new(write.clone(), TITLE, move |cx| {
                writer.write(cx.shell).map_err(CommandError::failed)
            })
            .available_when(move |shell, _, _| known.can_write(shell))
            .in_context_when_available(),
        )?;
        cx.command_keywords(&write, &["assistant", "ai", "claude", "unit", "generate"])?;
        cx.key_binding("ctrl-alt-w", write.clone(), None)?;
        let menu = MenuId::literal(MENU_CODE);
        cx.menu_item(menu, "write-tests", TITLE, write.clone(), None, 110)?;
        let context = MenuContext::Editor;
        cx.context_menu_item(context, "write-tests", TITLE, write, None, 320)
    }
}
