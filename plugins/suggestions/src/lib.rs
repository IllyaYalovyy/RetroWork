//! Suggestions: a bundled module with a pane that helps with code that the user
//! writes by hand.
//!
//! Nothing appears in the text by itself. The pane never opens on its own and
//! never takes the keyboard. It follows the caret while it is on screen.
//!
//! # What is missing
//!
//! The pane lists what the code at the caret still lacks, as the language server
//! knows it: the fields of a value, the arms of a `match`, or the items of an
//! `impl`. Where a struct is defined, it lists the fields that other code uses
//! already although the struct has none of the name. A key puts the selected one
//! into the text.
//!
//! If the user chose a language model, it proposes fields for a definition, and
//! values that fit the code for the fields of a value. It is asked once for
//! each struct, when the user pauses.
//!
//! # What is there already
//!
//! While the user begins a function, the pane lists those of the project that
//! are most like it. A model tells whether one of them does the same, or one of
//! the standard library.
//!
//! # What was overlooked
//!
//! The model also reads each function that the user changed, once they have left
//! it, and tells what they may have overlooked. Its remarks are listed in the
//! pane, without code. The user can make a comment of a remark, which then stays
//! with the lines.
//!
//! If the user wants that, a remark on an extremely critical mistake becomes a
//! comment by itself, also while the pane is hidden. The model looks for reasons
//! why such a remark is wrong before anybody gets to see it.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

mod caret;
mod code;
mod facts;
mod fields;
mod functions;
mod known;
mod needs;
mod overlooked;
mod pane;
mod remarks;
mod reuse;

use std::{path::Path, rc::Rc};

use retrowork_assistant::Assistant;
use retrowork_comments::Comments;
use retrowork_editor::MENU_EDIT;
use retrowork_host::work::Works;
use retrowork_language_server::{LanguageServers, MENU_CODE};
use retrowork_platform::{
    ActivationContext, ActivationError, Alarm, CommandDefinition, CommandError, CommandId,
    Dependency, DocumentId, MenuId, Module, ModuleManifest, Shell, ViewId, ViewLocation,
    core::MENU_VIEW, document_session::DocumentSession, host::Host, settings::SettingDefinition,
};
use retrowork_projects::ProjectWorkspace;
use semver::Version;

use known::FindAlike;
use needs::Needs;
use pane::Pane;
use remarks::{Remarks, Services};
use reuse::Reuse;

/// Module id.
pub const MODULE_ID: &str = "retrowork.suggestions";
/// The pane with the suggestions.
pub const VIEW_SUGGESTIONS: &str = "suggestions.list";
/// Shows the pane.
pub const COMMAND_SHOW: &str = "suggestions.show";
/// Puts the selected suggestion into the text, or shows the pane if it is hidden.
pub const COMMAND_INSERT: &str = "suggestions.insert";
/// Has the assistant read the function at the caret now, and shows the pane.
pub const COMMAND_CHECK: &str = "suggestions.check";
/// Lets the assistant comment on critical mistakes by itself, or not any more.
pub const COMMAND_CRITICAL: &str = "suggestions.comment-on-critical";
/// Whether the assistant comments on critical mistakes by itself.
const SETTING_CRITICAL: &str = "suggestions.critical-comments";

/// The most text of a file that is looked at, in bytes. The thread of the window
/// parses it when the caret rests, 20 milliseconds for 100 KB.
const MAX_TEXT: usize = 256 * 1024;

/// The Suggestions module. It depends on Editor, Assistant, Comments, Language
/// Servers and Projects.
pub struct SuggestionsModule;

impl Module for SuggestionsModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, "Suggestions", Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(retrowork_assistant::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(retrowork_comments::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(
                retrowork_language_server::MODULE_ID,
                "^0.1",
            ))
    }

    fn works(&self, works: &mut Works) {
        works.add::<FindAlike>();
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let assistant = cx.require_service::<Assistant>()?;
        let comments = cx.require_service::<Comments>()?;
        let servers = cx.require_service::<LanguageServers>()?;
        let critical = cx.setting(
            SettingDefinition::new(
                SETTING_CRITICAL,
                false,
                "Whether the assistant comments by itself when it finds an extremely critical \
                 mistake in a function that you changed. Then it reads each function that you \
                 leave, also while the Suggestions pane is closed.",
            )
            .user_only(),
        )?;
        let workspace = cx.require_service::<ProjectWorkspace>()?;
        let needs = Needs::new(
            Rc::clone(&assistant),
            Rc::clone(&workspace),
            servers,
            cx.host(),
        );
        let reuse = Rc::new(Reuse::new(
            Rc::clone(&assistant),
            Rc::clone(&workspace),
            cx.host(),
        ));
        let services = Services {
            assistant: Rc::clone(&assistant),
            comments: Rc::clone(&comments),
            workspace,
            settings: cx.require_service()?,
        };
        let remarks = Rc::new(Remarks::new(services, critical, cx.host()));
        cx.provide(Rc::clone(&needs))?;
        cx.provide(Rc::clone(&reuse))?;
        cx.provide(Rc::clone(&remarks))?;
        cx.observe_documents(needs.clone());
        cx.observe_documents(reuse.clone());
        cx.observe_documents(remarks.clone());
        let pane = Rc::new(Pane {
            needs,
            reuse,
            remarks: Rc::clone(&remarks),
            assistant,
            comments,
        });
        let view = ViewId::literal(VIEW_SUGGESTIONS);
        cx.view(
            view.clone(),
            "Suggestions",
            ViewLocation::Right,
            20,
            pane.clone(),
        )?;
        cx.view_on_demand(&view)?;
        contribute_pane_commands(cx, pane)?;
        contribute_remark_commands(cx, &remarks)
    }
}

/// Lets the observers of documents run at a time at which something is due.
fn alarm(host: &Host) -> Alarm {
    Alarm::new(host.own(), |_| {})
}

/// Whether the assistant may be told what is in the file at `path`, or why not.
fn may_see(assistant: &Assistant, workspace: &ProjectWorkspace, path: &Path) -> Result<(), String> {
    let root = workspace.root_of(path);
    let below = root.as_ref().and_then(|root| path.strip_prefix(root).ok());
    assistant.may_see(below.unwrap_or(path))
}

/// The commands that show the pane and use what it lists.
fn contribute_pane_commands(
    cx: &mut ActivationContext<'_>,
    pane: Rc<Pane>,
) -> Result<(), ActivationError> {
    let show = CommandId::literal(COMMAND_SHOW);
    cx.command(show.clone(), "Suggestions", move |cx| {
        cx.shell.show_view(ViewId::literal(VIEW_SUGGESTIONS));
        Ok(())
    })?;
    cx.command_keywords(&show, &["assistant", "ai", "fields"])?;
    let menu = MenuId::literal(MENU_VIEW);
    cx.menu_item(menu, "suggestions", "Suggestions", show, None, 102)?;

    let insert = CommandId::literal(COMMAND_INSERT);
    let known = Rc::clone(&pane);
    cx.register_command(
        CommandDefinition::new(insert.clone(), "Insert Suggestion", move |cx| {
            pane.insert_selected(cx.shell)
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

/// The commands that have the assistant look at functions.
fn contribute_remark_commands(
    cx: &mut ActivationContext<'_>,
    remarks: &Rc<Remarks>,
) -> Result<(), ActivationError> {
    let check = CommandId::literal(COMMAND_CHECK);
    let (known, asked) = (Rc::clone(remarks), Rc::clone(remarks));
    let title = "Have Assistant Check Function";
    cx.register_command(
        CommandDefinition::new(check.clone(), title, move |cx| {
            asked.check_here(cx.shell).map_err(CommandError::failed)?;
            cx.shell.show_view(ViewId::literal(VIEW_SUGGESTIONS));
            Ok(())
        })
        .available_when(move |shell, _, _| known.can_check(shell)),
    )?;
    cx.command_keywords(&check, &["claude", "ai", "review", "overlooked"])?;
    let menu = || MenuId::literal(MENU_CODE);
    cx.menu_item(menu(), "check-function", title, check, None, 111)?;

    let critical = CommandId::literal(COMMAND_CRITICAL);
    let (known, on, switched) = (Rc::clone(remarks), Rc::clone(remarks), Rc::clone(remarks));
    let title = "Let Assistant Comment on Critical Mistakes";
    cx.register_command(
        CommandDefinition::new(critical.clone(), title, move |cx| {
            switched
                .switch_critical(cx.shell)
                .map_err(CommandError::failed)
        })
        .available_when(move |_, _, _| known.can_look())
        .checked_when(move |_| on.comments_on_critical()),
    )?;
    cx.command_keywords(&critical, &["claude", "ai", "automatic", "warn"])?;
    cx.menu_item(menu(), "comment-on-critical", title, critical, None, 112)
}

/// The Rust file that the user edits, if any.
fn edited(shell: &Shell) -> Option<(DocumentId, DocumentSession)> {
    let document = shell.active_document()?;
    let session = document.provider.session()?;
    let is_rust = (session.path().extension()).is_some_and(|extension| extension == "rs");
    let is_small = session.text().len() <= MAX_TEXT;
    (is_rust && is_small && !session.is_read_only()).then_some((document.id, session))
}
