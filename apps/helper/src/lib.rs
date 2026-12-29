//! All that a window can ask for beside the files of a project.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

use std::path::Path;

use retrowork_assistant::AssistantModule;
use retrowork_cargo::CargoModule;
use retrowork_comments::CommentsModule;
use retrowork_editor::EditorModule;
use retrowork_file_finder::FileFinderModule;
use retrowork_host::work::Works;
use retrowork_language_server::LanguageServerModule;
use retrowork_local_history::LocalHistoryModule;
use retrowork_logs::LogsModule;
use retrowork_ninja::NinjaModule;
use retrowork_platform::{Module, workspace_edit::EditJournals};
use retrowork_projects::ProjectsModule;
use retrowork_rust::RustModule;
use retrowork_suggestions::SuggestionsModule;
use retrowork_terminal::TerminalModule;
use retrowork_test_writer::TestWriterModule;

/// The works of all modules. What has to outlast the helper is kept in the folder `state`.
pub fn works(state: &Path) -> Works {
    let mut works = Works::default();
    retrowork_platform::works(&mut works);
    // These are no `dyn Module`, which would bring along what a module does in a window.
    AssistantModule.works(&mut works);
    CargoModule.works(&mut works);
    CommentsModule::with_folder(None).works(&mut works);
    EditorModule.works(&mut works);
    FileFinderModule.works(&mut works);
    LanguageServerModule.works(&mut works);
    LocalHistoryModule::with_folder(None).works(&mut works);
    LogsModule.works(&mut works);
    NinjaModule.works(&mut works);
    ProjectsModule::with_local_state(Some(state.join("projects"))).works(&mut works);
    RustModule.works(&mut works);
    SuggestionsModule.works(&mut works);
    TerminalModule.works(&mut works);
    TestWriterModule.works(&mut works);
    retrowork_remote::works_there(&mut works);
    works.share(EditJournals::in_folder(state));
    works
}
