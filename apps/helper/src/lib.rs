//! All that a window can ask for beside the files of a project.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

use std::path::Path;

use retrowork_host::work::Works;
use retrowork_platform::workspace_edit::EditJournals;

/// The works of all modules. What has to outlast the helper is kept in the folder `state`.
pub fn works(state: &Path) -> Works {
    let mut works = Works::default();
    retrowork_platform::works(&mut works);
    retrowork_assistant::works(&mut works);
    retrowork_cargo::works(&mut works);
    retrowork_comments::works(&mut works);
    retrowork_editor::works(&mut works);
    retrowork_file_finder::works(&mut works);
    retrowork_git::works(&mut works);
    retrowork_language_server::works(&mut works);
    retrowork_local_history::works(&mut works);
    retrowork_logs::works(&mut works);
    retrowork_ninja::works(&mut works);
    retrowork_projects::works(Some(&state.join("projects")), &mut works);
    retrowork_rust::works(&mut works);
    retrowork_suggestions::works(&mut works);
    retrowork_terminal::works(&mut works);
    retrowork_test_writer::works(&mut works);
    retrowork_remote::works_there(&mut works);
    works.share(EditJournals::in_folder(state));
    works
}
