//! Suggestions: a bundled module with a pane that tells what the code at the
//! caret may need.
//!
//! Nothing appears in the text by itself. The pane never opens on its own and
//! never takes the keyboard. It follows the caret while it is on screen, and
//! a key puts the selected suggestion into the text.
//!
//! In a value of a struct, the pane lists the fields that it still lacks, as the
//! language server knows them: their types, their documentation, and what they
//! can get. Where a struct is defined, it lists the fields that other code uses
//! already although the struct has none of the name.
//!
//! If the user chose a language model, it proposes fields for a definition, and
//! values that fit the code for the fields of a value. It is asked once for
//! each struct, when the user pauses.

mod code;
mod facts;
mod fields;
mod pane;

use std::rc::Rc;

use retrowork_assistant::Assistant;
use retrowork_editor::MENU_EDIT;
use retrowork_language_server::LanguageServers;
use retrowork_platform::{
    ActivationContext, ActivationError, CommandDefinition, CommandId, Dependency, MenuId, Module,
    ModuleManifest, ViewId, ViewLocation, core::MENU_VIEW,
};
use semver::Version;

use pane::{Pane, Suggestions};

/// Module id.
pub const MODULE_ID: &str = "retrowork.suggestions";
/// The pane with the suggestions.
pub const VIEW_SUGGESTIONS: &str = "suggestions.list";
/// Shows the pane.
pub const COMMAND_SHOW: &str = "suggestions.show";
/// Puts the selected suggestion into the text, or shows the pane if it is hidden.
pub const COMMAND_INSERT: &str = "suggestions.insert";

/// The Suggestions module. It depends on Editor, Assistant and Language Servers.
pub struct SuggestionsModule;

impl Module for SuggestionsModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, "Suggestions", Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(retrowork_assistant::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(
                retrowork_language_server::MODULE_ID,
                "^0.1",
            ))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let assistant = cx.require_service::<Assistant>()?;
        let servers = cx.require_service::<LanguageServers>()?;
        let suggestions = Suggestions::new(assistant, servers, cx.inbox());
        cx.provide(Rc::clone(&suggestions))?;
        cx.observe_documents(suggestions.clone());
        let view = || ViewId::literal(VIEW_SUGGESTIONS);
        let pane = Rc::new(Pane(Rc::clone(&suggestions)));
        cx.view(view(), "Suggestions", ViewLocation::Right, 20, pane)?;
        cx.view_on_demand(&view())?;

        let show = CommandId::literal(COMMAND_SHOW);
        cx.command(show.clone(), "Suggestions", move |cx| {
            cx.shell.show_view(view());
            Ok(())
        })?;
        cx.command_keywords(&show, &["assistant", "ai", "fields"])?;
        let menu = MenuId::literal(MENU_VIEW);
        cx.menu_item(menu, "suggestions", "Suggestions", show, None, 402)?;

        let insert = CommandId::literal(COMMAND_INSERT);
        let known = Rc::clone(&suggestions);
        cx.register_command(
            CommandDefinition::new(insert.clone(), "Insert Suggestion", move |cx| {
                suggestions.insert_selected(cx.shell)
            })
            .available_when(move |shell, _, _| known.can_insert(shell)),
        )?;
        let menu = MenuId::literal(MENU_EDIT);
        cx.menu_item(
            menu,
            "insert-suggestion",
            "Insert Suggestion",
            insert.clone(),
            None,
            410,
        )?;
        cx.key_binding("ctrl-alt-i", insert, None)
    }
}
