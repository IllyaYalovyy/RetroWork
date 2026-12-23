//! User workflows of the demo application, written once and run by every
//! driver: against GPUI's headless test platform and against the real
//! executable with X11 input.
//!
//! Each scenario starts from a freshly started application with the sample
//! packages and no saved state. A user-visible workflow that is not listed
//! here is not covered by UI tests.

use std::{cell::Cell, path::Path, time::Duration};

use retrowork_platform::{DockLayout, ViewLocation};
use retrowork_workbench::semantics::{Rect, UiNode, UiSnapshot};

use crate::{
    driver::{FileChange, Outcome, Ui, UiDriver},
    sabotage::{Fault, Sabotage},
};

mod cargo_actions;
mod coverage;
mod debug;
mod definition;
mod dependencies;
mod dependency_changes;
mod editor_groups;
mod everyday;
mod follow;
mod git;
mod git_marks;
mod git_sync;
mod module_recovery;
mod open_folder;
mod panes;
mod problem_details;
mod shortcuts;
mod terminal;
mod toolbar;
mod verification;
pub use cargo_actions::{
    CARGO_ACTIONS, DROPPED_CARGO_CHECK, choose_cargo_check, prepare_cargo_check,
};
pub use coverage::{DROPPED_COVERAGE, TEST_COVERAGE, choose_coverage, prepare_coverage};
pub use debug::{
    attach_selected_process, click_debug_caller, prepare_attach_process, prepare_debug,
    prepare_debug_frame, toggle_debug_breakpoint,
};
pub use definition::{
    DROPPED_DEFINITION_CONTROL, RUST_DEFINITION, exercise as exercise_definitions,
    follow_method_definition, prepare_definition_pointer, seed_definitions,
};
pub use dependencies::{
    CARGO_DEPENDENCIES, DROPPED_DEPENDENCIES, expand_dependencies, open_dependencies,
};
pub use dependency_changes::{
    CARGO_DEPENDENCY_CHANGES, DROPPED_DEPENDENCY_CONFIRM, confirm_dependency_change,
    prepare_dependency_change,
};
use editor_groups::editor_groups;
pub use editor_groups::{
    DROPPED_GROUP_TAB, EDITOR_GROUPS, MISAIMED_GROUP_TAB, arrange_groups, expect_arranged_groups,
    prepare_groups, switch_group_tab,
};
use everyday::everyday_rust;
pub use everyday::{
    EVERYDAY_MODULE, apply_everyday_rename, build_and_debug_everyday, everyday_analyzer_issue,
    expect_everyday_analyzer_ready, expect_everyday_rename_unapplied, open_everyday_main,
    prepare_everyday_rename, recover_everyday_analyzer, recover_everyday_manifest, search_everyday,
};
use follow::follow_active_file;
pub use follow::{
    DROPPED_FOLLOWED_TAB, FOLLOW_FILE, MISAIMED_FOLLOWED_TAB, prepare_followed_tabs, seed_follow,
    switch_followed_tab,
};
pub use git::{
    DROPPED_GIT_CHANGES, DROPPED_GIT_COMMIT, DROPPED_GIT_REVIEW, GIT_REVIEW, click_git_commit,
    commit_everyday, expect_git_commit_undelivered, git_fixture, next_git_change, open_git_changes,
    prepare_git_commit, prepare_git_review, review_git_changes, seed_git, seed_row_icons_git,
};
pub use git_marks::{
    DROPPED_MARKED_EDIT, GIT_MARKS, check_git_marks, extend_marked_line, prepare_git_marks,
};
pub use git_sync::{
    DROPPED_BRANCH_PICKER, GIT_SYNC, open_branch_shortcut, recover_git_sync, seed_git_sync,
};
pub use module_recovery::{
    APPLICATION, DROPPED_MODULE_RETRY, MODULE_RECOVERY, browse_installed_modules,
    expect_modules_unread, expect_modules_unread_after_retry, explain_missing_worker,
    explain_nested_failure, retry_modules, use_project_without_modules,
};
pub use open_folder::{
    DROPPED_OPEN_FOLDER, MISAIMED_OPEN_FOLDER, OPEN_FOLDER, choose_open_folder, prepare_open_folder,
};
use panes::side_panes;
pub use panes::{DROPPED_PANE_DIVIDER, MISAIMED_PANE_DIVIDER, SIDE_PANES, choose_right_pane};
pub use problem_details::{
    DETAILS_PROJECTS, DROPPED_PROBLEM_DETAILS, PROBLEM_DETAILS, exercise_problem_details,
    expect_problem_details_closed, open_problem_by_enter, prepare_problem_details,
    select_problem_by_keyboard,
};
pub use shortcuts::{DROPPED_SHORTCUT, KEYBOARD_SHORTCUTS, open_by_shortcut};
pub use terminal::*;
pub use toolbar::{
    MISAIMED_TOOLBAR_RUN, TOOLBAR_PROJECTS, TOOLBAR_TARGETS, prepare_toolbar_run, run_from_toolbar,
    toolbar_at_narrow_width, toolbar_targets,
};
pub use verification::{
    DROPPED_STATUS_RETRY, MISAIMED_STATUS_DETAILS, NARROW_WINDOW, RUST_STATUS, finish_status,
    prepare_status_retry, read_check_failure, retry_status_check, seed_verification,
};

/// One user workflow.
pub struct Scenario {
    /// Stable name, used on the command line and in reports.
    pub name: &'static str,
    /// What the scenario proves, for reports.
    pub proves: &'static str,
    /// Performs the workflow and checks what the window shows.
    pub run: fn(&mut Ui<'_>) -> Outcome,
    /// Needs real processes (the plugin executable, Cargo) and real time, so
    /// it runs only against the real application.
    pub native_only: bool,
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

/// Native workflow for testing unsaved source from the editor.
pub const CARGO_EDITOR_TEST: &str = "cargo-test-editor-revisions";
/// Drops the click that approves saving and starting Cargo.
pub const DROPPED_LAUNCH_CONFIRMATION: &str = "dropped-pointer-approving-cargo-save";

/// Native file creation, opening and renaming with Rust analysis.
pub const SOURCE_FILES: &str = "create-open-and-rename-source-files";
/// Pointer fault applied to the Rename button.
pub const DROPPED_FILE_RENAME: &str = "dropped-pointer-confirming-file-rename";

/// Creates Cargo packages through the workbench and system chooser.
pub const CARGO_CREATION: &str = "create-cargo-projects";

/// Opens icon-bearing rows in Projects, Changes, Find File and Search Results.
pub const PROJECT_ROW_ICONS: &str = "project-row-icons";
/// Drops the shortcut leading to the icon-bearing Git Changes rows.
pub const DROPPED_ROW_ICONS: &str = "dropped-row-icons-changes-shortcut";
/// Drops the click on Binary after the new project form is filled.
pub const DROPPED_CARGO_CREATION: &str = "dropped-pointer-choosing-binary";
const CARGO_CREATION_NAME: &str = "view.cargo.new-project.input";
const CARGO_CREATION_BINARY: &str = "view.cargo.new-project.input.binary";
const CARGO_CREATION_LIBRARY: &str = "view.cargo.new-project.input.library";

/// Workbench controls and sample package discovery in a Linux installation.
pub const INSTALLED_APP: &str = "installed-application";
/// Drops the click on About after opening the Help menu.
pub const DROPPED_ABOUT: &str = "dropped-pointer-opening-about";

/// Native Rust editing and testing in one workspace session.
pub const EVERYDAY_RUST: &str = "everyday-rust-edit-and-test";
/// Drops the Apply click in the everyday workflow's rename preview.
pub const DROPPED_EVERYDAY_RENAME: &str = "dropped-pointer-applying-everyday-rename";

/// Click and edit a source with the sample gutter plugin active.
pub const GUTTER_MARKS: &str = "source-gutter-marks";
/// Drops the click on the sample gutter after opening the source.
pub const DROPPED_GUTTER_CLICK: &str = "dropped-source-gutter-click";

/// Launches, steps, pauses and stops the real Rust debug fixture.
pub const DEBUG_RUST: &str = "debug-rust";
/// Drops the first breakpoint gutter click on the debug fixture.
pub const DROPPED_DEBUG_BREAKPOINT: &str = "dropped-debug-breakpoint";
/// Drops the click on an available caller frame after stopping in its callee.
pub const DROPPED_DEBUG_FRAME: &str = "dropped-debug-frame";

/// Debugs one Cargo test and attaches to a running fixture process.
pub const DEBUG_TEST_ATTACH: &str = "debug-test-and-attach";
/// Drops Enter in the process picker and detects the missing attach request.
pub const DROPPED_ATTACH: &str = "dropped-attach-enter";

/// Scenarios every driver runs, in the order reports list them.
pub const SCENARIOS: &[Scenario] = &[
    Scenario {
        name: PROJECT_ROW_ICONS,
        proves: "shows project, package, target, module, folder, generated-source and file icons during pointer navigation and keyboard search; shows the active project, warning and Git marks",
        run: project_row_icons,
        native_only: true,
    },
    Scenario {
        name: KEYBOARD_SHORTCUTS,
        proves: "opens and searches Keyboard Shortcuts, edits the keymap, verifies contextual dispatch, warnings and menu hints, and retries after an unreadable replacement",
        run: shortcuts::run,
        native_only: false,
    },
    Scenario {
        name: TEST_COVERAGE,
        proves: "measures workspace, package and configured tests, opens measured source, navigates uncovered lines, marks edits stale, clears results and retries after cancellation and failure",
        run: coverage::run,
        native_only: true,
    },
    Scenario {
        name: EXTERNAL_TERMINAL,
        proves: "opens shells from the Project menu, palette, shortcut and both tree contexts in the correct directory",
        run: external_terminal,
        native_only: false,
    },
    Scenario {
        name: CARGO_CREATION,
        proves: "creates and opens a binary through the system folder chooser, refreshes a workspace with a new library, and reports collisions, Cargo errors and exclusions",
        run: create_cargo_projects,
        native_only: true,
    },
    Scenario {
        name: INSTALLED_APP,
        proves: "launches outside the checkout, browses the nested modules of a crate, opens and closes About, and runs the bundled and separately installed process example commands",
        run: installed_application,
        native_only: true,
    },
    Scenario {
        name: GIT_REVIEW,
        proves: "opens HEAD and index comparisons, navigates and reverts hunks, undoes the revert, and edits and saves through the ordinary source",
        run: git::git_changes,
        native_only: true,
    },
    Scenario {
        name: GIT_MARKS,
        proves: "keeps existing Git marks in every observed frame while typing in and outside a comparison, inserting, deleting, undoing, saving and switching tabs; matches the settled marks with git diff and rejects marks that briefly disappear",
        run: git_marks::git_marks,
        native_only: true,
    },
    Scenario {
        name: GIT_SYNC,
        proves: "uses both Git menus and the branch shortcut to create and switch branches, fetch, pull, push, cancel, stash, pop and recover real merge and rebase conflicts",
        run: git_sync::git_sync,
        native_only: true,
    },
    Scenario {
        name: DEBUG_TEST_ATTACH,
        proves: "debugs exactly the selected test from the Run menu, Test Results and cursor, then filters, attaches, detaches and reattaches to a live process through XTEST",
        run: debug::debug_test_and_attach,
        native_only: true,
    },
    Scenario {
        name: DEBUG_RUST,
        proves: "starts a saved Cargo binary, inspects threads, stack and variables, edits watches and breakpoint rules, evaluates expressions, and controls execution through XTEST",
        run: debug::debug_rust,
        native_only: true,
    },
    Scenario {
        name: GUTTER_MARKS,
        proves: "toggles a sample plugin mark with the pointer, follows the marked line through a keyboard edit and undo, and leaves the source unchanged when toggling",
        run: source_gutter_marks,
        native_only: true,
    },
    Scenario {
        name: EVERYDAY_RUST,
        proves: "opens and edits a Cargo checkout from a clean profile, navigates across crates and back, inspects and dismisses a compiler diagnostic, retries a Cargo tool failure, repairs the selected test, and preserves the build, debug, search, Git and recovery workflow",
        run: everyday_rust,
        native_only: true,
    },
    Scenario {
        name: SOURCE_FILES,
        proves: "creates and opens files with the system choosers, navigates a new module with rust-analyzer, and keeps unsaved text through a collision, Cancel, filesystem rename, Save and restart",
        run: source_files,
        native_only: true,
    },
    Scenario {
        name: "source-edit-save-and-close",
        proves: "typing, undo, save and redo preserve text; dirty tabs block close and exit",
        run: source_edit_save_and_close,
        native_only: true,
    },
    Scenario {
        name: "save-as-overwrite",
        proves: "Save As from its shortcut and File > Save As asks before replacing an existing file and names it; Escape, Enter and Cancel keep both files and the document; Replace writes the file, moves the tab to it and keeps undo; a file that changed while the question was open is not overwritten and the status says so; a file open in another document is refused with a reason and no question",
        run: save_as_overwrite,
        native_only: true,
    },
    Scenario {
        name: "find-replace-and-go-to-line",
        proves: "Edit > Find, Replace and Go to Line and their shortcuts open the bar above a source; typing, Enter, Shift+Enter, the option toggles and the next and previous buttons find text by case, whole word and regular expression and count the matches; an invalid expression is reported without changing the document; Replace and Replace All edit the document as one undo step each; Go to Line moves the cursor and refuses values outside the document; Escape and the close buttons return focus to the editor",
        run: find_replace_and_go_to_line,
        native_only: true,
    },
    Scenario {
        name: "line-editing-and-brackets",
        proves: "Edit > Toggle Comment, Indent, Outdent, Duplicate Line, Move Line Up, Move Line Down and Delete Line and their NetBeans shortcuts change the cursor line or every selected line, each as one undo step; Toggle Comment keeps indentation and is refused with a reason where the language has no line comment; in Rust, typing a bracket or quote, Enter and a lifetime behave predictably and the bracket matching the one at the cursor is marked",
        run: line_editing_and_brackets,
        native_only: true,
    },
    Scenario {
        name: SAMPLE_LANGUAGE,
        proves: "opens a sample script in the native file picker, types paired delimiters, toggles a selection's comments, and saves the edited script",
        run: edit_sample_language,
        native_only: true,
    },
    Scenario {
        name: "rust-syntax-highlighting",
        proves: "Rust sources are coloured by syntax, recoloured as incomplete code is typed, and plain text stays uncoloured",
        run: rust_syntax_highlighting,
        native_only: true,
    },
    Scenario {
        name: "external-changes-to-open-source",
        proves: "another program's edits refresh clean buffers, keep unsaved edits with a visible conflict, and deletion is flagged",
        run: external_changes_to_open_source,
        native_only: true,
    },
    Scenario {
        name: OPEN_CARGO_CHECKOUT,
        proves: "Open Folder cancels cleanly, discovers a fresh Cargo checkout without writing metadata, navigates a workspace member in Projects, applies newly shared metadata on reopen while keeping the selected target, and offers a retry for a broken manifest while the editor stays usable",
        run: open_cargo_checkout,
        native_only: true,
    },
    Scenario {
        name: OPEN_FOLDER,
        proves: "one Open Folder command in the menu, palette and shortcut initializes fresh plain and Ninja folders, focuses an open project, and explains invalid metadata without changing it",
        run: open_folder::open_folder,
        native_only: true,
    },
    Scenario {
        name: "multiple-project-roots",
        proves: "folder controls open, switch and close multiple roots and copy source text",
        run: multiple_project_roots,
        native_only: true,
    },
    Scenario {
        name: "native-plugin-view",
        proves: "a typed plugin renderer handles pointer, Enter and Space through one control",
        run: native_plugin_view,
        native_only: false,
    },
    Scenario {
        name: "project-command-availability",
        proves: "unavailable project commands expose reasons and reject keyboard execution",
        run: project_command_availability,
        native_only: true,
    },
    Scenario {
        name: "tree-selection-opens-log",
        proves: "clicking a tree node changes the centre content",
        run: tree_selection_opens_log,
        native_only: false,
    },
    Scenario {
        name: "tabs-and-panels-switch",
        proves: "document tabs, bottom panels, tab close and tree folders respond to clicks",
        run: tabs_and_panels_switch,
        native_only: false,
    },
    Scenario {
        name: "menu-by-pointer",
        proves: "menus open, run their command, close on Escape, and occlude what is under them",
        run: menu_by_pointer,
        native_only: false,
    },
    Scenario {
        name: "toolbar-and-shortcut-run-plugin-command",
        proves: "a command contributed by a bundled plugin changes the Output from toolbar and keyboard",
        run: toolbar_and_shortcut_run_plugin_command,
        native_only: false,
    },
    Scenario {
        name: "filter-by-keyboard",
        proves: "a shortcut moves focus to the filter and typed text filters the records",
        run: filter_by_keyboard,
        native_only: false,
    },
    Scenario {
        name: "declarative-package-contributions",
        proves: "menu items and shortcuts from a data-only package drive a module's command",
        run: declarative_package_contributions,
        native_only: false,
    },
    Scenario {
        name: "record-detail",
        proves: "selecting a table row shows the record in the bottom dock",
        run: record_detail,
        native_only: false,
    },
    Scenario {
        name: "command-error-is-visible",
        proves: "a failing command reports in the status bar and the Output",
        run: command_error_is_visible,
        native_only: false,
    },
    Scenario {
        name: "contributed-controls-reach-their-commands",
        proves: "the remaining menu items, toolbar buttons, shortcuts and dock tabs do what they say",
        run: contributed_controls_reach_their_commands,
        native_only: false,
    },
    Scenario {
        name: "dock-layout-controls",
        proves: "dragging a dock's divider resizes it within its limits; View menu items and shortcuts hide, show and reset the docks",
        run: dock_layout_controls,
        native_only: false,
    },
    Scenario {
        name: SIDE_PANES,
        proves: "navigation tabs switch above a visible Outline; the divider between them resizes both; View > Outline hides and shows only Outline; View > Right Pane and the command palette put one bottom pane at a time in a resizable right dock and return it to its place; Reset Layout restores every pane and the tabs of a fresh launch",
        run: side_panes,
        native_only: false,
    },
    Scenario {
        name: FOLLOW_FILE,
        proves: "opening files, quick tab changes, a definition, Back, Forward, a problem and a module-creating quick fix reveal the active file in Projects, between two projects with the same file names and under closed modules; Files and Changes show it when chosen, a clean file selects nothing in Changes, Outline follows the caret, typing reaches the editor and the run target stays",
        run: follow_active_file,
        native_only: true,
    },
    Scenario {
        name: "process-plugin-action",
        proves: "a command implemented by an out-of-process plugin changes the Output",
        run: process_plugin_action,
        native_only: true,
    },
    Scenario {
        name: "project-open-and-browse",
        proves: "the system picker opens a configured Cargo project whose targets open their source",
        run: project_open_and_browse,
        native_only: true,
    },
    Scenario {
        name: "project-build-and-run",
        proves: "Build and Run stream Cargo's output and report success",
        run: project_build_and_run,
        native_only: true,
    },
    Scenario {
        name: CARGO_ACTIONS,
        proves: "runs Check, Clippy, Clean and Build Documentation by Run menu, project context and shortcuts, follows compiler and lint problems, opens the generated index through the desktop, and stops and retries a running check",
        run: cargo_actions::run,
        native_only: true,
    },
    Scenario {
        name: CARGO_DEPENDENCIES,
        proves: "workspace target groups and lazy dependencies work with native input; a writable Git checkout uses the workspace's rust-analyzer for definitions, documentation and references and rejects writes",
        run: dependencies::browse_dependencies,
        native_only: true,
    },
    Scenario {
        name: CARGO_DEPENDENCY_CHANGES,
        proves: "Cargo adds and removes each dependency kind, updates one or all locked packages, and protects unsaved manifests and cancelled previews",
        run: dependency_changes::manage_dependencies,
        native_only: true,
    },
    Scenario {
        name: "project-workspace-dependencies",
        proves: "workspace dependencies and build scripts run through selected Cargo targets",
        run: project_workspace_dependencies,
        native_only: true,
    },
    Scenario {
        name: "project-diagnostics",
        proves: "a failed build lists its error in Problems, which opens the file at the line",
        run: project_diagnostics,
        native_only: true,
    },
    Scenario {
        name: TOOLBAR_TARGETS,
        proves: "Build and Run follow their selectors, which name the project and target; Run starts the selected binary of one project while the other project's `main.rs` is shown, and both `main.rs` tabs name their folders; a library is marked as unable to run in the selector, its tooltip, its menu and Run; icons with tooltips, text below icons and text only fit wide and narrow windows, Build Configuration and Build work by keyboard in text only, and the chosen style is kept after a restart",
        run: toolbar_targets,
        native_only: true,
    },
    Scenario {
        name: PROBLEM_DETAILS,
        proves: "Problems lists Cargo's errors before rust-analyzer's notes; a double-click and Enter open Problem Details for a real Cargo error, with its project, code, span labels, note, help, rustc's text and its explanation of the code, and for rust-analyzer's error in the second of two projects with the same file names, with its code and explanation; their places open, and after an edit and a rebuild the details and their place still belong to that project",
        run: exercise_problem_details,
        native_only: true,
    },
    Scenario {
        name: "project-tests",
        proves: "Test reports passing and failing test runs for the selected package",
        run: project_tests,
        native_only: true,
    },
    Scenario {
        name: CARGO_EDITOR_TEST,
        proves: "testing from the editor asks before saving, cancellation starts no Cargo process, and Cargo tests the failing edit and the repaired revision on rerun",
        run: cargo_test_editor_revisions,
        native_only: true,
    },
    Scenario {
        name: SOURCE_TESTS,
        proves: "the gutter runs the pointed unit and integration test with the caret on a sibling, opens the failure and reruns the fix, then debugs the configured integration case at its breakpoint",
        run: source_tests,
        native_only: true,
    },
    Scenario {
        name: CURSOR_RUN,
        proves: "Run and Test at Cursor use rust-analyzer to select one test, a module, or main; Rerun Last previews and repeats the original launch across projects and configurations",
        run: cursor_run_and_rerun,
        native_only: true,
    },
    Scenario {
        name: "cargo-configuration-and-test-results",
        proves: "Test Results lists each test with its output and place, which opens; reruns by menu and keyboard keep the tested package; a feature added to Release in the configurations dialog and chosen in the Run menu makes Test pass; a run configuration created, renamed, duplicated and deleted in the dialog passes arguments and a machine-local environment value to Run with Debug pinned; the Run menu and the toolbar selectors switch run and build configurations; Stop keeps finished results and names what is missing",
        run: cargo_configuration_and_test_results,
        native_only: true,
    },
    Scenario {
        name: "configurations-dialog-controls",
        proves: "the configurations dialog opens by shortcut and closes by Escape; it creates build configurations by activation and by typed name, renames, duplicates, deletes and activates them, sets profile, feature flags, target triple, Cargo arguments and environment, refuses an unknown target triple, deleting a pinned build configuration and the last one; run configurations choose target, shared and machine working directories, environment and a pinned build configuration, and the default follows the selected target",
        run: configurations_dialog_controls,
        native_only: true,
    },
    Scenario {
        name: "rust-analysis-follows-build-configuration",
        proves: "switching the build configuration by menu and toolbar restarts rust-analyzer with its features and keeps unsaved text; editing an inactive configuration restarts nothing",
        run: rust_analysis_follows_build_configuration,
        native_only: true,
    },
    Scenario {
        name: RUST_POLICY,
        proves: "the Run menu opens the selected Cargo project's effective Rust policy; mouse and keyboard change each option after consent, preserve the unsaved editor, and cause compiler and Clippy results to appear in Problems and the editor on save",
        run: rust_project_policy,
        native_only: true,
    },
    Scenario {
        name: "ninja-project-actions",
        proves: "a second provider shares Build, Run and Test and adds its own Clean action",
        run: ninja_project_actions,
        native_only: true,
    },
    Scenario {
        name: PROJECT_TOOLCHAIN,
        proves: "Project Health reports each workspace's toolchain and missing components and refreshes while its manifest is invalid. A member with a conflicting toolchain still gets analysis, and hovering in Build Output reveals each pinned command.",
        run: project_toolchain,
        native_only: true,
    },
    Scenario {
        name: PROJECT_REFRESH,
        proves: "Reload Project and Project Health retry rediscover a Cargo workspace in place; manifest errors keep the last good model, external lockfile, toolchain and Cargo configuration changes refresh analysis, and added, renamed and removed Rust files update the expanded tree",
        run: project_refresh,
        native_only: true,
    },
    Scenario {
        name: RUST_STATUS,
        proves: "The status bar identifies discovery, real rust-analyzer work and concurrent Cargo builds, separates compiler errors from an analyzer failure, and tracks a recheck and saved changes in the correct workspace.",
        run: verification::rust_status,
        native_only: false,
    },
    Scenario {
        name: LANGUAGE_HEALTH,
        proves: "Project Health reports discovery, build and analysis failures and their controls recover each one; the status bar shows progress and the Tools menu opens the active project's server stderr and trace",
        run: language_health,
        native_only: true,
    },
    Scenario {
        name: "rust-analyzer-lifecycle",
        proves: "two Cargo packages use one workspace server, the Tools menu restarts it with both documents, and closing the project stops it while the tabs stay open",
        run: rust_analyzer_lifecycle,
        native_only: true,
    },
    Scenario {
        name: "rust-analyzer-diagnostics-and-navigation",
        proves: "rust-analyzer errors are underlined and listed in Problems, and definitions, references and symbols open the right file and place by keyboard, menu and pointer; Alt+Left and Alt+Right return from a definition and a listed result; outdated results are refused; Navigation and Problems chosen for the right dock by keyboard show each location and message and open it",
        run: rust_analyzer_diagnostics_and_navigation,
        native_only: true,
    },
    Scenario {
        name: RUST_DEFINITION,
        proves: "F12 resolves a shadowed binding at the caret and Ctrl+Click follows a receiver method under the pointer into a different crate, with editor focus, a modifier underline, and Back and Forward",
        run: definition::run,
        native_only: true,
    },
    Scenario {
        name: RUST_SEMANTIC_HIGHLIGHTING,
        proves: "real rust-analyzer foreground colors differ from syntax colors in light and dark themes, and saving the semantic highlighting setting switches between them",
        run: rust_semantic_highlighting,
        native_only: true,
    },
    Scenario {
        name: RUST_MODULE_TREE,
        proves: "fresh Projects and Files views browse a Cargo workspace, open module declarations and ordinary files, show diagnostics in both trees, and run same-named binaries from the selected package",
        run: rust_module_tree,
        native_only: true,
    },
    Scenario {
        name: MODULE_RECOVERY,
        proves: "a narrow project tree shows why modules cannot be read and how to recover, below a library and below a disabled module six levels deep, keeps Files and source errors usable, and shows the modules in other files after the program is restored and Retry module analysis is clicked or the target reopened",
        run: module_recovery::module_recovery,
        native_only: true,
    },
    Scenario {
        name: RUST_MACRO_EXPANSION,
        proves: "Code > Expand Macro and its shortcut show recursive Rust expansion in an isolated, read-only tab; source edits mark it stale, Find File excludes it, and unavailable expansions explain why",
        run: rust_macro_expansion,
        native_only: true,
    },
    Scenario {
        name: RUST_OUTLINE,
        proves: "the Outline menu, shortcut and symbol rows work with real input; nested symbols follow unsaved text and tab changes, and caret motion highlights its symbol and keeps it in view in a list taller than the pane",
        run: rust_outline,
        native_only: true,
    },
    Scenario {
        name: RUST_SYMBOL_NAVIGATION,
        proves: "Go menu declaration, type and implementation jumps, incoming and outgoing call results, and live workspace symbol search by menu and Ctrl+T with result selection by Enter and pointer, using rust-analyzer",
        run: rust_symbol_navigation,
        native_only: true,
    },
    Scenario {
        name: "rust-analyzer-assistance",
        proves: "documentation, signature help, completion, rename and code actions run only from their commands, by keyboard and menu; a rename changes two open files and one command takes it back; a picked completion or action is one undo step",
        run: rust_analyzer_assistance,
        native_only: true,
    },
    Scenario {
        name: RUST_COMPLETION_IMPORT,
        proves: "Ctrl+Space lists types defined only in an unsaved dependency buffer; Escape and outside clicks dismiss, Tab and single click insert the type and its import, and one undo restores the source",
        run: rust_completion_import,
        native_only: true,
    },
    Scenario {
        name: RUST_EXTRACT_FUNCTION,
        proves: "Code Actions extracts several selected Rust statements with rust-analyzer, and one editor undo restores the exact source",
        run: rust_extract_function,
        native_only: true,
    },
    Scenario {
        name: RUST_MISSING_ITEMS,
        proves: "Alt+Enter opens rust-analyzer actions at the caret; keyboard and mouse select the native trait and match assists; the editor previews, applies and undoes each edit, then Cargo checks the completed fixture",
        run: rust_missing_items,
        native_only: true,
    },
    Scenario {
        name: LANGUAGE_EDIT_PREVIEW,
        proves: "F2 and Code > Rename Symbol preview changes across two Cargo packages, Cancel preserves the open buffer and closed file, Apply changes both, and Code > Undo Language Edit restores them",
        run: language_edit_preview,
        native_only: true,
    },
    Scenario {
        name: RUST_FORMATTING,
        proves: "Code menu and shortcut format the editor buffer with one undo step, selection formatting remains local, Organize Imports applies an advertised source action, and the Settings file enables formatting before Save",
        run: rust_formatting,
        native_only: true,
    },
    Scenario {
        name: RUSTFMT_PROJECT_STYLE,
        proves: "Real rust-analyzer and rustfmt use the Cargo package edition and its rustfmt.toml to format unsaved Rust",
        run: rustfmt_project_style,
        native_only: true,
    },
    Scenario {
        name: LANGUAGE_RESOURCE_PREVIEW,
        proves: "Mouse scrolling reveals the tenth Code Actions row, whose preview renders Create, Rename and Delete paths and can be cancelled without changing files",
        run: language_resource_preview,
        native_only: true,
    },
    Scenario {
        name: "file-finder-search-and-open",
        proves: "Find File lists files of every open project with their projects, honours ignore rules and the generated-source setting, and opens the selected file by keyboard, menu and pointer",
        run: file_finder_search_and_open,
        native_only: true,
    },
    Scenario {
        name: PROJECT_TEXT_SEARCH,
        proves: "Find in Projects searches current and all projects, filters text and paths, searches unsaved edits, opens a match with history, and removes results on close",
        run: project_text_search,
        native_only: true,
    },
    Scenario {
        name: PROJECT_REPLACEMENT,
        proves: "Replace in Projects previews capture expansions, excludes a file and a match, skips a stale file, edits open and closed files, and undoes both from one menu item",
        run: project_replacement,
        native_only: true,
    },
    Scenario {
        name: "file-finder-live-changes",
        proves: "Find File follows files created, renamed, deleted and newly ignored by other programs, and drops a project's files when it closes",
        run: file_finder_live_changes,
        native_only: true,
    },
    Scenario {
        name: "navigation-history",
        proves: "Go > Back and Forward and Alt+Left and Alt+Right return to the places left by Find File and Go to Line jumps and are disabled with a reason where there is none; a closed file is reopened, a place past the end of a shortened file lands at its end, and a place whose file was removed is skipped with a message",
        run: navigation_history,
        native_only: true,
    },
    Scenario {
        name: "settings-precedence-and-live-reload",
        proves: "File > Settings… and its shortcut list every setting with value, source and description; the search field filters them; the buttons open the user and project files in the editor, whose saved edits apply at once with project over user over default and limit Find File; an invalid file is rejected with file, key and reason while the last valid value stays; a setting that needs a restart says so; the active project's file follows project switches",
        run: settings_precedence_and_live_reload,
        native_only: true,
    },
    Scenario {
        name: "editor-and-appearance-settings",
        proves: "the Settings document lists the editor and theme settings; Tab and Enter insert the indentation in effect in a Rust source and the status line names it; a saved settings file switches the workbench and the open editor to the dark theme, a larger font and tab characters at once, with syntax and diagnostic colours drawn in both themes; an .editorconfig and a rustfmt.toml take precedence over the settings for the file; \"system\" follows the desktop and an invalid theme is refused",
        run: editor_and_appearance_settings,
        native_only: true,
    },
    Scenario {
        name: "context-menus",
        proves: "right-clicking a Projects node, a Test Results node, a Language Servers row and a place in the editor selects what is under the pointer and offers the commands that apply there, disabled with a reason where their availability says so, such as Cut and Copy without selected text; Open, Build, Run, Test, Close Project, Rerun Tests, Rerun Failed Tests, Restart Language Server (only the row's server), Cut, Copy, Paste and every Go and Code command run from these menus on that item, also on a word clicked inside a selection that is kept; the menu key and Shift+F10 open the menu of the focused editor or of the selected node or row; Escape closes a menu without running anything",
        run: context_menus,
        native_only: true,
    },
    Scenario {
        name: "command-palette",
        proves: "Ctrl+Shift+P and View > Command Palette… list every command with its menu path and shortcut; typing filters them by fuzzy match; Enter and a click run the entry where the user was, with the editor's selection and cursor; arrow keys move the highlight; a command that cannot run is shown with its reason and is refused by Enter and click; Escape and a click outside close the palette without running anything and give the keyboard back to the editor or find field that had it; Close and Close Project explain why they are disabled in an empty workbench; log and Find File commands show their reasons in menus and the palette while a source is active; the shortcut replaces an open context menu; a command that asks for focus gets it",
        run: command_palette,
        native_only: true,
    },
    Scenario {
        name: "project-cancel",
        proves: "Stop ends a running program from the toolbar, the menu and the keyboard",
        run: project_cancel,
        native_only: true,
    },
    Scenario {
        name: EDITOR_GROUPS,
        proves: "a tab's context menu, the View menu and their shortcuts split the editor area right and down; files open in the group with the focus from Files and Problems; a click or a shortcut moves the focus, and typing, Go to Line, Find, Files and diagnostics follow it; one unsaved file shown twice shares its text, save state and undo, while each view keeps its caret and scrolling, and the other view stays usable when one closes; the divider and Grow and Shrink Group resize the groups; Close Group, closing a group's last tab and Reset Layout leave one group with every document open",
        run: editor_groups,
        native_only: false,
    },
];

/// Native workflow for analysis progress, diagnostics and recovery.
pub const LANGUAGE_HEALTH: &str = "language-server-progress-and-project-health";

const ANALYSIS_STATUS: &str = "status.analysis";
const HEALTH_TAB: &str = "dock.bottom.tab.projects.health";
const LOG_TAB: &str = "dock.bottom.tab.language-server.log";
const HEALTH_ENTRIES: &str = "view.projects.health.node.";
const WORKSPACE_FIXTURE: &str = "fixtures/workspace";

/// Waits for a work-done report and opens Tools through pointer input.
pub fn open_tools_during_analysis(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_text(ANALYSIS_STATUS, "Indexing 42%")?;
    ui.click("menu.tools")
}

/// Uses the menu item now visible in Tools to open the scoped log.
pub fn open_language_server_log(ui: &mut Ui<'_>) -> Outcome {
    ui.click("menu.tools.show-language-server-log")?;
    ui.expect_selected(LOG_TAB, true)
}

/// Opens the Rust target in the workspace restored for the health scenario.
pub fn open_health_main(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_selected(PROJECTS_TAB, true)?;
    ui.double_click(&project_node("target:app:bin:app"))?;
    ui.expect_text_contains("doc.source", "fn main() {")
}

fn language_health(ui: &mut Ui<'_>) -> Outcome {
    open_health_main(ui)?;
    ui.expect_text(ANALYSIS_STATUS, "Indexing 42%")?;
    ui.expect_text(&format!("{ANALYSIS_STATUS}.progress"), "42%")?;
    ui.expect_tooltip(ANALYSIS_STATUS, "workspace crates")?;
    ui.expect_absent(&format!("{ANALYSIS_STATUS}.spinner"))?;
    let mark = ui.trace_mark()?;
    ui.press("f12")?;
    ui.expect_text_contains("status.message", "results may be incomplete")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.f12"),
            ("command.executed", "language-server.definition"),
        ],
    )?;
    ui.checkpoint("analysis-loading")?;

    let mark = ui.trace_mark()?;
    open_tools_during_analysis(ui)?;
    open_language_server_log(ui)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.tools.show-language-server-log"),
            ("command.executed", "language-server.show-log"),
        ],
    )?;
    ui.expect_text_contains("view.language-server.log.header", "rust-analyzer for ")?;
    ui.expect_text_contains("view.language-server.log.header", "/fixtures/workspace")?;
    let log = "view.language-server.log.line.";
    let log_area = ui.visible("dock.bottom")?.bounds.center();
    ui.scroll_at(log_area, -8)?;
    ui.wait_for("server stderr and trace in the log view", |snapshot| {
        let lines = snapshot.with_prefix(log);
        lines
            .iter()
            .any(|line| line.label == "stderr: fake server stderr for analysis")
            && lines
                .iter()
                .any(|line| line.label == "trace: fake server trace for analysis")
    })?;
    ui.checkpoint("project-server-log")?;

    reach_dock_tab(ui, "bottom", HEALTH_TAB)?;
    ui.expect_selected(HEALTH_TAB, true)?;
    ui.click(LOG_TAB)?;
    ui.expect_selected(LOG_TAB, true)?;
    ui.change_file(
        &format!("{WORKSPACE_FIXTURE}/.retrowork-e2e-loaded"),
        FileChange::Write(""),
    )?;
    ui.click("doc.source")?;
    ui.press("f12")?;
    ui.expect_text(ANALYSIS_STATUS, "Analysis ready")?;
    ui.expect_absent(&format!("{ANALYSIS_STATUS}.progress"))?;
    ui.expect_text_contains("status.message", "results may be incomplete")?;

    let stall = format!("{WORKSPACE_FIXTURE}/.retrowork-e2e-stall");
    ui.change_file(&stall, FileChange::Write(""))?;
    let mark = ui.trace_mark()?;
    ui.press("f12")?;
    ui.expect_text_contains(
        "status.message",
        "did not answer textDocument/definition within 8 seconds",
    )?;
    ui.expect_trace(
        mark,
        &[(
            "language-server.timeout",
            "did not answer textDocument/definition",
        )],
    )?;
    ui.expect_text(ANALYSIS_STATUS, "Analysis unavailable")?;
    ui.expect_text(&format!("{ANALYSIS_STATUS}.severity"), "error")?;
    expect_label(ui, &project_node("project"), "⚠ workspace")?;
    reach_dock_tab(ui, "bottom", HEALTH_TAB)?;
    let server = health_entry(ui, "Language Server (rust-analyzer)", "did not answer")?;
    expect_label(ui, &format!("{server}/action"), "↻ Restart Language Server")?;
    ui.checkpoint("analysis-failed")?;

    ui.change_file(&stall, FileChange::Remove)?;
    let mark = ui.trace_mark()?;
    ui.double_click(&format!("{server}/action"))?;
    ui.expect_trace(
        mark,
        &[("command.executed", "language-server.restart-server")],
    )?;
    ui.expect_text(ANALYSIS_STATUS, "Analysis ready")?;
    ui.expect_absent(&server)?;
    expect_label(ui, &project_node("project"), "workspace (Cargo)")?;
    ui.checkpoint("analysis-restarted")?;

    let failed_root = ui
        .wait_for("the marked discovery in Projects", |snapshot| {
            snapshot
                .with_prefix("view.projects.tree.node.discovery-")
                .iter()
                .any(|row| row.label.contains("⚠") && row.label.contains("discovery failed"))
        })?
        .with_prefix("view.projects.tree.node.discovery-")[0]
        .id
        .clone();
    ui.click(LOG_TAB)?;
    ui.expect_selected(HEALTH_TAB, false)?;
    reveal_project_item(ui, &failed_root)?;
    let mark = ui.trace_mark()?;
    ui.double_click(&failed_root)?;
    ui.expect_selected(HEALTH_TAB, true)?;
    ui.expect_trace(mark, &[("view.activated", "projects.health")])?;
    let discovery = health_entry(ui, "Discovery", "is not a directory")?;
    expect_label(ui, &format!("{discovery}/action"), "↻ Retry Discovery")?;
    ui.checkpoint("discovery-failed")?;

    ui.change_file("fixtures/broken", FileChange::Rename("fixtures/repairable"))?;
    ui.double_click(&format!("{discovery}/action"))?;
    ui.expect_text_contains("status.message", "Opened broken")?;
    ui.expect_absent(&discovery)?;
    ui.expect_absent(&failed_root)?;
    ui.click("menu.tools")?;
    ui.wait_for(
        "the new active project to have no server log yet",
        |snapshot| {
            snapshot
                .find("menu.tools.show-language-server-log")
                .is_some_and(|item| {
                    item.disabled_reason
                        .as_deref()
                        .is_some_and(|reason| reason.contains("active project"))
                })
        },
    )?;
    ui.press("escape")?;

    ui.press("f11")?;
    expect_task(ui, "Build broken: failed (exit code 101)")?;
    expect_label(ui, "view.projects.tree.node.p2/project", "⚠ broken")?;
    reach_dock_tab(ui, "bottom", HEALTH_TAB)?;
    let build = health_entry(ui, "Build", "exit code 101")?;
    expect_label(ui, &format!("{build}/action"), "↻ Retry Build")?;
    ui.checkpoint("build-failed")?;

    ui.change_file(
        "fixtures/repairable/src/main.rs",
        FileChange::Write("fn main() {}\n"),
    )?;
    ui.double_click(&format!("{build}/action"))?;
    expect_task(ui, "Build broken: succeeded")?;
    expect_label(ui, "view.projects.tree.node.p2/project", "broken (Cargo)")?;
    reach_dock_tab(ui, "bottom", HEALTH_TAB)?;
    ui.expect_absent(&build)?;
    ui.checkpoint("build-retried")?;
    retry_workspace_lookup(ui)
}

/// Project toolchain selection, missing-component guidance and tool launches.
pub const PROJECT_TOOLCHAIN: &str = "project-rust-toolchain";
/// Control that drops the click on the Project Health menu item.
pub const DROPPED_TOOLCHAIN_HEALTH: &str = "dropped-pointer-opening-project-toolchain";

/// Selects Project Health from the open Project menu.
pub fn choose_toolchain_health(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click("menu.project.project-health")?;
    ui.expect_selected(HEALTH_TAB, true)?;
    ui.expect_trace(mark, &[("command.executed", "projects.show-health")])
}

fn project_toolchain(ui: &mut Ui<'_>) -> Outcome {
    select_workspace_main(ui)?;
    ui.click("menu.project")?;
    choose_toolchain_health(ui)?;
    let details = "view.projects.health.node.details-";
    let toolchain = "workspace · Rust toolchain";
    health_entry(ui, toolchain, "beta-")?;
    health_entry(ui, toolchain, "rustc ")?;
    health_entry(ui, toolchain, "rust-toolchain.toml")?;
    let missing = health_entry(
        ui,
        "workspace · clippy is missing",
        "rustup component add clippy --toolchain beta-",
    )?;
    health_entry(ui, "broken · Rust toolchain", "· default")?;
    health_entry(
        ui,
        "workspace · rust-src is missing",
        "rustup component add rust-src --toolchain beta-",
    )?;
    ui.checkpoint("selection-and-missing-component")?;

    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.expect_text(ANALYSIS_STATUS, "Analysis ready")
    })?;
    ui.expect_file("rustup/analyzer-selection", "beta")?;
    ui.expect_file("rustup/install-attempt", "")?;
    let mark = ui.trace_mark()?;
    ui.press("f11")?;
    expect_task(ui, "Build bin app: succeeded")?;
    ui.expect_trace(mark, &[("task.started", "beta-")])?;
    expect_stopped_output(
        ui,
        &[
            "beta-",
            "/bin/cargo build",
            "/bin/rust-analyzer",
            "IDE supplies a private Rust tool PATH prefix",
        ],
    )?;
    ui.checkpoint("pinned-build-and-analysis")?;
    inspect_command_tooltip(
        ui,
        "/bin/cargo build",
        "--message-format=json",
        "cargo-command",
    )?;
    inspect_command_tooltip(
        ui,
        "/bin/rust-analyzer",
        "rustup run beta-",
        "analyzer-command",
    )?;

    let manifest = ui.read_file(REFRESH_MANIFEST)?;
    ui.change_file(REFRESH_MANIFEST, FileChange::Replace("[invalid"))?;
    ui.click("menu.project")?;
    choose_toolchain_health(ui)?;
    let reload = health_entry(ui, "workspace · Reload", "expected")?;
    let mark = ui.trace_mark()?;
    ui.change_file("fixtures/workspace/rust-toolchain.toml", FileChange::Remove)?;
    health_entry(ui, toolchain, "stable-")?;
    health_entry(ui, toolchain, "· default")?;
    ui.expect_absent(&missing)?;
    ui.expect_trace(
        mark,
        &[("language-server.workspace-refreshed", "rust-analyzer")],
    )?;
    ui.wait_for("both project toolchains", |snapshot| {
        snapshot.with_prefix(details).len() == 2
    })?;
    ui.expect_present(&reload)?;
    ui.expect_present(&project_node("target:app:bin:app"))?;
    ui.checkpoint("updated-toolchain")?;
    ui.change_file(REFRESH_MANIFEST, FileChange::Replace(&manifest))?;
    ui.expect_absent(&reload)?;
    health_entry(ui, toolchain, "· default")?;
    ui.expect_file("rustup/analyzer-selection", "stable")?;
    ui.expect_file("rustup/competing-cargo-used", "")?;
    ui.change_file("rustup/analyzer-selection", FileChange::Replace(""))?;
    ui.change_file("rustup/remove-sources", FileChange::Replace("armed"))?;
    ui.click("menu.tools")?;
    ui.click(RESTART_LANGUAGE_SERVERS)?;
    ui.expect_file("rustup/remove-sources", "removed")?;
    ui.expect_file("rustup/analyzer-selection", "stable")?;
    health_entry(
        ui,
        "workspace · rust-src is missing",
        "rustup component add rust-src --toolchain stable-",
    )?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.expect_text(ANALYSIS_STATUS, "Analysis ready")
    })?;
    ui.expect_file("rustup/install-attempt", "")?;
    ui.expect_file("rustup/competing-cargo-used", "")?;
    ui.checkpoint("sources-removed-during-launch")
}

fn inspect_command_tooltip(
    ui: &mut Ui<'_>,
    command: &str,
    arguments: &str,
    checkpoint: &str,
) -> Outcome {
    let snapshot = ui.wait_for("the command row in Build Output", |snapshot| {
        snapshot.with_prefix(OUTPUT_LINE).iter().any(|row| {
            !row.id.ends_with(".tooltip") && row.visible.is_some() && row.label.contains(command)
        })
    })?;
    let row = snapshot
        .with_prefix(OUTPUT_LINE)
        .into_iter()
        .find(|row| {
            !row.id.ends_with(".tooltip") && row.visible.is_some() && row.label.contains(command)
        })
        .expect("the command is visible");
    ui.scroll_at(row.visible.expect("visible row").center(), 0)?;
    let id = format!("{}.tooltip", row.id);
    ui.wait_for_up_to(
        Duration::from_secs(5),
        "the full command under the pointer",
        |snapshot| {
            snapshot.find(&id).is_some_and(|tooltip| {
                tooltip.visible == Some(tooltip.bounds)
                    && tooltip.label.contains(command)
                    && tooltip.label.contains(arguments)
            })
        },
    )?;
    ui.expect_painted(&id, "command text", true, |[r, g, b]| r.max(g).max(b) < 80)?;
    ui.checkpoint(checkpoint)
}

/// Native refresh and recovery of an open Cargo project.
pub const PROJECT_REFRESH: &str = "project-refresh";
/// Pointer fault applied to the Reload Project menu item.
pub const DROPPED_PROJECT_RELOAD: &str = "dropped-pointer-reloading-project";
const RELOAD_PROJECT_ITEM: &str = "menu.project.reload-project";
const REFRESH_MANIFEST: &str = "fixtures/workspace/Cargo.toml";

fn project_refresh(ui: &mut Ui<'_>) -> Outcome {
    prepare_project_reload(ui)?;
    ui.checkpoint("reload-menu")?;
    choose_project_reload(ui)?;
    ui.checkpoint("manual-reload")?;

    browse_files(ui, "app/src")?;
    let added = file_node("app/src/refresh_added.rs");
    let renamed = file_node("app/src/refresh_renamed.rs");
    ui.expect_present(&file_node("app/src/main.rs"))?;
    ui.click(PROJECTS_TAB)?;
    let main = select_workspace_main(ui)?;
    let target = project_node("target:app:bin:app");
    ui.expect_selected(&target, true)?;
    ui.click(FILES_TAB)?;
    ui.expect_text(ANALYSIS_STATUS, "Analysis ready")?;
    ui.change_file(
        "fixtures/workspace/app/src/refresh_added.rs",
        FileChange::Write("pub const VALUE: i32 = 1;\n"),
    )?;
    ui.expect_present(&added)?;
    ui.change_file(
        "fixtures/workspace/app/src/refresh_added.rs",
        FileChange::Rename("fixtures/workspace/app/src/refresh_renamed.rs"),
    )?;
    ui.expect_present(&renamed)?;
    ui.expect_absent(&added)?;
    ui.click(PROJECTS_TAB)?;
    ui.expect_selected(&target, true)?;
    ui.expect_selected(&format!("doc.tab.projects.source:{main}"), true)?;
    ui.checkpoint("renamed-source")?;
    ui.click(FILES_TAB)?;
    // Until Files shows the row, its absence would not prove the removal, and
    // a later update could move Cargo.toml away from the pointer.
    ui.expect_present(&renamed)?;
    ui.change_file(
        "fixtures/workspace/app/src/refresh_renamed.rs",
        FileChange::Remove,
    )?;
    ui.expect_absent(&renamed)?;

    let manifest = ui.read_file(REFRESH_MANIFEST)?;
    browse_files(ui, ".")?;
    reveal_project_item(ui, &file_node("Cargo.toml"))?;
    ui.double_click(&file_node("Cargo.toml"))?;
    ui.expect_text_contains("doc.source", "[workspace]")?;
    ui.press("ctrl-home")?;
    ui.press("home")?;
    ui.type_text("!")?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-s")?;
    ui.expect_trace(mark, &[("project.refresh_failed", "cargo metadata")])?;
    ui.click(PROJECTS_TAB)?;
    expect_label(ui, &project_node("project"), "⚠ workspace")?;
    ui.expect_present(&project_node("target:app:bin:app"))?;
    reach_dock_tab(ui, "bottom", HEALTH_TAB)?;
    let problem = health_entry(ui, "Reload", "cargo metadata")?;
    let retry = format!("{problem}/action");
    expect_label(ui, &retry, "↻ Reload Project")?;
    ui.checkpoint("unhealthy")?;
    let mark = ui.trace_mark()?;
    ui.double_click(&retry)?;
    ui.expect_trace(mark, &[("project.reload_started", "1")])?;
    ui.expect_text_contains("status.message", "Reload failed for workspace")?;
    let mark = ui.trace_mark()?;
    ui.change_file(
        REFRESH_MANIFEST,
        FileChange::Replace(&manifest.replace(", \"slow\"", "")),
    )?;
    ui.expect_trace(
        mark,
        &[
            ("project.refreshed", "workspace"),
            ("language-server.workspace-refreshed", "rust-analyzer"),
        ],
    )?;
    ui.expect_absent(&project_node("unit:slow"))?;
    ui.expect_absent(&problem)?;
    ui.expect_present(&format!("doc.tab.projects.source:{main}"))?;
    ui.checkpoint("recovered")?;
    let mark = ui.trace_mark()?;
    let mut expected = Vec::new();
    for (path, text) in [
        ("fixtures/workspace/Cargo.lock", "version = 4\n"),
        (
            "fixtures/workspace/rust-toolchain.toml",
            "[toolchain]\nchannel = \"stable\"\n",
        ),
        (
            "fixtures/workspace/.cargo/config.toml",
            "[build]\nincremental = false\n",
        ),
    ] {
        ui.change_file(path, FileChange::Replace(text))?;
        expected.extend([
            ("project.refreshed", "workspace"),
            ("language-server.workspace-refreshed", "rust-analyzer"),
        ]);
        ui.expect_trace(mark, &expected)?;
    }
    ui.expect_text(ANALYSIS_STATUS, "Analysis ready")?;
    ui.checkpoint("workspace-inputs")
}

/// Opens the new menu before introducing a fault on its Reload Project item.
pub fn prepare_project_reload(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_present(&project_node("target:app:bin:app"))?;
    ui.click("menu.project")?;
    ui.expect_present(RELOAD_PROJECT_ITEM)
}

/// Uses the actual menu item and checks that its command was delivered.
pub fn choose_project_reload(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(RELOAD_PROJECT_ITEM)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", RELOAD_PROJECT_ITEM),
            ("command.executed", "projects.reload-project"),
            ("project.refreshed", "workspace"),
        ],
    )
}

pub(crate) const WORKSPACE_RETRY_TRACE: [(&str, &str); 2] = [
    ("command.executed", "language-server.restart-server"),
    (
        "language-server.workspace-lookup-failed",
        "fixtures/repairable",
    ),
];

fn retry_workspace_lookup(ui: &mut Ui<'_>) -> Outcome {
    const MANIFEST: &str = "fixtures/repairable/Cargo.toml";
    ui.change_file(MANIFEST, FileChange::Write("[invalid"))?;
    let workspace = project_node("project");
    reveal_project_item(ui, &workspace)?;
    ui.click(&workspace)?;
    let target = "view.projects.tree.node.p2/target:broken:bin:broken";
    reveal_project_item(ui, target)?;
    ui.double_click(target)?;
    ui.expect_text(ANALYSIS_STATUS, "Analysis unavailable")?;
    expect_label(ui, "view.projects.tree.node.p2/project", "⚠ broken")?;
    let lookup = health_entry(ui, "Workspace Lookup", "expected `]`")?;
    expect_label(ui, &format!("{lookup}/action"), "↻ Retry Workspace Lookup")?;
    ui.checkpoint("workspace-lookup-failed")?;

    let mark = ui.trace_mark()?;
    ui.double_click(&format!("{lookup}/action"))?;
    ui.expect_trace(mark, &WORKSPACE_RETRY_TRACE)?;
    ui.checkpoint("workspace-lookup-repeated")?;
    ui.change_file(
        "fixtures/repairable/.retrowork-e2e-loaded",
        FileChange::Write(""),
    )?;
    ui.change_file(
        MANIFEST,
        FileChange::Write(include_str!("../../../fixtures/projects/broken/Cargo.toml")),
    )?;
    ui.expect_text(ANALYSIS_STATUS, "Analysis ready")?;
    expect_label(ui, "view.projects.tree.node.p2/project", "broken (Cargo)")?;
    ui.expect_absent(&lookup)?;
    ui.checkpoint("workspace-lookup-retried")
}

fn health_entry(ui: &mut Ui<'_>, component: &str, reason: &str) -> Outcome<String> {
    let matches = |node: &&retrowork_workbench::semantics::UiNode| {
        node.label.contains(component)
            && node.label.contains(reason)
            && !node.id.ends_with("/action")
    };
    let snapshot = ui.wait_for(
        &format!("Project Health entry for {component}"),
        |snapshot| snapshot.with_prefix(HEALTH_ENTRIES).iter().any(&matches),
    )?;
    Ok(snapshot
        .with_prefix(HEALTH_ENTRIES)
        .into_iter()
        .find(matches)
        .unwrap()
        .id
        .clone())
}

/// Element id of the Language Servers tab in the bottom dock.
pub const LANGUAGE_SERVERS_TAB: &str = "dock.bottom.tab.language-server.servers";
/// Element id of the first server in the Language Servers view.
pub const LANGUAGE_SERVER_ROW: &str = "view.language-server.servers.row.0";
/// Element id of Tools > Restart Language Servers.
pub const RESTART_LANGUAGE_SERVERS: &str = "menu.tools.restart-language-servers";

/// How long rust-analyzer may take to start for the fixture workspace and
/// to answer. Its first analysis runs `cargo metadata` and loads the
/// standard library, which takes more than a minute on a host busy with the
/// other tests of the suite.
const RUST_ANALYZER_PATIENCE: Duration = Duration::from_secs(180);

const ADDED_MODULE: &str = "fixtures/workspace/app/src/added_module.rs";
/// Path where the new Rust module ends up after the filesystem rename.
pub const MOVED_MODULE: &str = "fixtures/workspace/app/src/moved_module.rs";
const OCCUPIED: &str = "fixtures/workspace/app/src/occupied.rs";
const MODULE_TEXT: &str = "pub const ANSWER: i32 = 42;";
/// Text saved to the new path after editing the module.
pub const MOVED_MODULE_TEXT: &str = "pub const ANSWER: i32 = 43;";
const RENAME_NAME: &str = "dialog.rename-file.name";
const RENAME_CONFIRM: &str = "dialog.rename-file.confirm";

fn source_files(ui: &mut Ui<'_>) -> Outcome {
    open_project(ui, "workspace", "workspace")?;
    browse_files(ui, "app/src")?;
    ui.expect_present(&file_node("app/src/main.rs"))?;

    let mark = ui.trace_mark()?;
    ui.press("ctrl-n")?;
    ui.choose_save_path(None)?;
    ui.expect_no_trace(mark, "file.created")?;
    ui.expect_count("doc.tab.projects.source:", 0)?;
    choose(ui, "file", "new-file")?;
    ui.choose_save_path(None)?;
    ui.expect_no_trace(mark, "file.created")?;
    ui.right_click(&file_node("app/src"))?;
    choose_context(ui, FILES_MENU, "new-file", "projects.new-file")?;
    ui.choose_save_path(Some(ADDED_MODULE))?;
    ui.expect_trace(
        mark,
        &[
            ("command.executed", "editor.new-file"),
            ("file.created", ADDED_MODULE),
        ],
    )?;
    let (added_tab, _) = selected_document(ui, "projects.source")?;
    ui.expect_text("doc.source", "")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_file(ADDED_MODULE, "")?;
    ui.checkpoint("empty-module")?;
    replace_source_text(ui, MODULE_TEXT)?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;

    ui.press("ctrl-alt-o")?;
    ui.choose_file(None)?;
    ui.expect_selected(&added_tab, true)?;
    ui.change_file("outside.rs", FileChange::Write("// outside the project\n"))?;
    choose(ui, "file", "open-file")?;
    ui.choose_file(Some("outside.rs"))?;
    ui.expect_text("doc.source", "// outside the project")?;
    let (outside, _) = selected_document(ui, "projects.source")?;
    ui.click(&format!("{outside}.close"))?;

    const CRATE_ROOT: &str = "fixtures/workspace/app/src/main.rs";
    ui.press("ctrl-alt-o")?;
    ui.choose_file(Some(CRATE_ROOT))?;
    ui.expect_text_contains("doc.source", "fn main()")?;
    let (main_tab, _) = selected_document(ui, "projects.source")?;
    let main_text = ui.read_file(CRATE_ROOT)?;
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.type_text("mod added_module;")?;
    ui.press("enter")?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_file(CRATE_ROOT, &format!("mod added_module;\n{main_text}"))?;
    navigate_to_module(ui, &added_tab)?;
    ui.expect_text("doc.source", MODULE_TEXT)?;
    ui.checkpoint("module-definition")?;
    ui.press("ctrl-p")?;
    find_files(ui, "added_module", 1)?;
    ui.expect_text_contains("doc.row.0", "app/src/added_module.rs")?;
    ui.press("ctrl-enter")?;
    ui.expect_selected(&added_tab, true)?;

    replace_source_text(ui, MOVED_MODULE_TEXT)?;
    const OCCUPIED_TEXT: &str = "// preserve this file\n";
    ui.change_file(OCCUPIED, FileChange::Write(OCCUPIED_TEXT))?;
    ui.expect_present(&file_node("app/src/added_module.rs"))?;
    enter_file_rename(ui, "app/src/added_module.rs", "occupied.rs")?;
    ui.click(RENAME_CONFIRM)?;
    ui.expect_text_contains("status.message", "Cannot rename")?;
    ui.expect_text_contains("status.message", "exists")?;
    ui.expect_selected(&added_tab, true)?;
    ui.expect_text("doc.source", MOVED_MODULE_TEXT)?;
    ui.expect_file(OCCUPIED, OCCUPIED_TEXT)?;
    ui.expect_file(ADDED_MODULE, MODULE_TEXT)?;
    ui.checkpoint("collision-preserved")?;

    enter_file_rename(ui, "app/src/added_module.rs", "moved_module.rs")?;
    ui.checkpoint("rename-dialog")?;
    let mark = ui.trace_mark()?;
    ui.click("dialog.rename-file.cancel")?;
    ui.expect_absent(RENAME_CONFIRM)?;
    ui.expect_trace(mark, &[("dialog.closed", "rename-file.cancel")])?;
    ui.expect_no_trace(mark, "file.renamed")?;
    ui.expect_selected(&added_tab, true)?;
    ui.expect_text("doc.source", MOVED_MODULE_TEXT)?;
    ui.expect_file(ADDED_MODULE, MODULE_TEXT)?;
    expect_missing_file(ui, MOVED_MODULE)?;

    enter_file_rename(ui, "app/src/added_module.rs", "moved_module.rs")?;
    confirm_file_rename(ui, MOVED_MODULE)?;
    let tab_prefix = added_tab
        .strip_suffix(ADDED_MODULE)
        .ok_or_else(|| format!("expected the created file's tab, got {added_tab}"))?;
    let moved_tab = format!("{tab_prefix}{MOVED_MODULE}");
    ui.expect_selected(&moved_tab, true)?;
    ui.expect_absent(&added_tab)?;
    ui.expect_text("doc.source", MOVED_MODULE_TEXT)?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.expect_selected(&file_node("app/src/moved_module.rs"), true)?;
    ui.expect_absent(&file_node("app/src/added_module.rs"))?;
    expect_missing_file(ui, ADDED_MODULE)?;
    ui.expect_file(MOVED_MODULE, MODULE_TEXT)?;
    ui.checkpoint("renamed-dirty-tab")?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_file(MOVED_MODULE, MOVED_MODULE_TEXT)?;

    ui.press("ctrl-p")?;
    find_files(ui, "added_module", 0)?;
    find_files(ui, "moved_module", 1)?;
    ui.expect_text_contains("doc.row.0", "app/src/moved_module.rs")?;
    ui.press("ctrl-enter")?;
    ui.expect_selected(&moved_tab, true)?;
    ui.click(&main_tab)?;
    ui.expect_text_contains("doc.source", "mod added_module;")?;
    ui.expect_file(CRATE_ROOT, &format!("mod added_module;\n{main_text}"))?;
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.press("shift-end")?;
    ui.type_text("mod moved_module;")?;
    ui.expect_text("doc.source", "mod moved_module;")?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;
    navigate_to_module(ui, &moved_tab)?;
    ui.expect_text("doc.source", MOVED_MODULE_TEXT)?;
    if source_tabs(ui)?.len() != 2 {
        return Err("expected one tab for the renamed source and one for the crate root".into());
    }
    ui.checkpoint("moved-module-definition")
}

fn navigate_to_module(ui: &mut Ui<'_>, target: &str) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    for _ in 0..6 {
        ui.press("right")?;
    }
    ui.expect_text_contains("doc.position", "Ln 1, Col 7")?;
    let mark = ui.trace_mark()?;
    until_answered(
        ui,
        |ui| ui.press("f12"),
        |snapshot| snapshot.find(target).is_some_and(|tab| tab.selected),
    )?;
    ui.expect_trace(mark, &[("command.executed", "language-server.definition")])
}

fn enter_file_rename(ui: &mut Ui<'_>, node: &str, name: &str) -> Outcome {
    ui.click(FILES_TAB)?;
    reveal_project_item(ui, &file_node(node))?;
    ui.right_click(&file_node(node))?;
    choose_context(ui, FILES_MENU, "rename-file", "projects.rename-file")?;
    ui.click(RENAME_NAME)?;
    ui.press("ctrl-a")?;
    ui.type_text(name)?;
    ui.expect_text(RENAME_NAME, name)
}

/// Prepares the rename dialog before faulting its confirmation click.
pub fn prepare_file_rename_control(ui: &mut Ui<'_>) -> Outcome {
    open_project(ui, "workspace", "workspace")?;
    browse_files(ui, "app/src")?;
    enter_file_rename(ui, "app/src/main.rs", "moved_module.rs")
}

/// Clicks the Rename button and requires a filesystem move in the trace.
pub fn confirm_file_rename(ui: &mut Ui<'_>, destination: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(RENAME_CONFIRM)?;
    ui.expect_trace(mark, &[("file.renamed", destination)])
}

fn expect_missing_file(ui: &mut Ui<'_>, path: &str) -> Outcome {
    match ui.read_file(path) {
        Err(error) if error.contains("No such file or directory") => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Err(format!("{path} still exists")),
    }
}

/// Opens files in two packages, restarts their shared server from Tools,
/// and closes the workspace through the File menu.
fn rust_analyzer_lifecycle(ui: &mut Ui<'_>) -> Outcome {
    let main = open_workspace_main(ui)?;
    ui.double_click(&project_node("target:greeter:lib:greeter"))?;
    ui.expect_text_contains("doc.source", "pub fn greeting")?;
    let (library, _) = selected_document(ui, "projects.source")?;
    ui.click(LANGUAGE_SERVERS_TAB)?;
    ui.expect_selected(LANGUAGE_SERVERS_TAB, true)?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_trace(0, &[("project.refreshed", "workspace")])
    })?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "2", "0")
    })?;
    ui.checkpoint("rust-analyzer-ready")?;
    let mark = ui.trace_mark()?;
    ui.click("menu.tools")?;
    ui.click(RESTART_LANGUAGE_SERVERS)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("ui.mouse_down", ""),
            ("command.executed", "language-server.restart"),
        ],
    )?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "2", "1")
    })?;
    ui.checkpoint("rust-analyzer-restarted")?;
    ui.click(BOTTOM_OUTPUT)?;
    ui.expect_output_contains("rust-analyzer for ")?;
    ui.expect_output_contains("/workspace is ready")?;
    ui.click(LANGUAGE_SERVERS_TAB)?;
    let mark = ui.trace_mark()?;
    ui.click("menu.file")?;
    ui.click("menu.file.close-project")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("language-server.project-closed", "rust-analyzer for "),
            ("command.executed", "projects.close"),
        ],
    )?;
    ui.expect_absent(LANGUAGE_SERVER_ROW)?;
    ui.expect_present(&format!("doc.tab.projects.source:{main}"))?;
    ui.expect_present(&library)?;
    ui.checkpoint("workspace-server-stopped")
}

/// Waits until the view shows one rust-analyzer at the workspace root with
/// the expected state, document count and restart count.
fn expect_rust_analyzer(ui: &mut Ui<'_>, state: &str, documents: &str, restarts: &str) -> Outcome {
    expect_rust_analyzer_at(ui, "/workspace", state, documents, restarts)
}

fn expect_rust_analyzer_at(
    ui: &mut Ui<'_>,
    root_suffix: &str,
    state: &str,
    documents: &str,
    restarts: &str,
) -> Outcome {
    let expected =
        format!("rust-analyzer {state} with {documents} documents after {restarts} restarts");
    ui.wait_for(&expected, |snapshot| {
        if snapshot
            .with_prefix("view.language-server.servers.row.")
            .len()
            != 1
        {
            return false;
        }
        let Some(value) = snapshot
            .find(LANGUAGE_SERVER_ROW)
            .and_then(|row| row.value.as_deref())
        else {
            return false;
        };
        let cells: Vec<&str> = value.split('\t').collect();
        cells.len() == 5
            && cells[0] == "rust-analyzer"
            && cells[1].ends_with(root_suffix)
            && cells[2] == state
            && cells[3] == documents
            && cells[4] == restarts
    })
    .map(drop)
}

/// Element id of the Navigation tab in the bottom dock.
pub const NAVIGATION_TAB: &str = "dock.bottom.tab.language-server.locations";
/// Prefix of the rows of the Navigation view.
const NAVIGATION_ROW: &str = "view.language-server.locations.row.";
/// Prefix of the rows of the Problems view.
const PROBLEM_ROW: &str = "view.projects.problems.row.";

fn rust_analyzer_diagnostics_and_navigation(ui: &mut Ui<'_>) -> Outcome {
    let main = open_workspace_main(ui)?;
    diagnose_and_navigate_rust(ui, &main)
}

/// With the workspace fixture's `app/src/main.rs` open as `main`, waits until
/// rust-analyzer is ready, then:
///
/// - types a module without a file, sees rust-analyzer's error underlined
///   in the editor and listed in Problems, and selects it to move the cursor
///   back to it;
/// - goes to the definition of `greeter::greeting` in the other package with
///   F12 and from the Go menu;
/// - lists references to the unsaved call from the Go menu in the greeter
///   package, and with Shift+F12 in `main.rs`, opening both;
/// - lists document symbols with Ctrl+Shift+O and from the Go menu and opens
///   one, and sees a symbol refused after its file was edited.
pub fn diagnose_and_navigate_rust(ui: &mut Ui<'_>, main: &str) -> Outcome {
    let main_tab = format!("doc.tab.projects.source:{main}");
    ui.click(LANGUAGE_SERVERS_TAB)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "1", "0")
    })?;

    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.type_text("mod missing;")?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.position", "Ln 2, Col 1")?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.expect_text_contains("doc.diagnostics", "Error 1:1 unresolved module")
    })?;
    ui.checkpoint("diagnostic-underlined")?;
    ui.click(PROBLEMS_TAB)?;
    let problem = row_where(ui, PROBLEM_ROW, |cells| {
        cells.starts_with("error\tunresolved module")
            && cells.ends_with("app/src/main.rs:1:1\trust-analyzer")
    })?;
    ui.checkpoint("problem-listed")?;
    ui.click(&problem)?;
    ui.expect_text_contains("doc.position", "Ln 1, Col 1")?;
    ui.checkpoint("problem-opened")?;

    // `greeting` in `greeter::greeting("RetroWork")`, now on line 3.
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.press("down")?;
    ui.press("down")?;
    for _ in 0..29 {
        ui.press("right")?;
    }
    ui.expect_text_contains("doc.position", "Ln 3, Col 30")?;
    let mark = ui.trace_mark()?;
    until_answered(ui, |ui| ui.press("f12"), in_greeter)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.f12"),
            ("command.executed", "language-server.definition"),
        ],
    )?;
    ui.checkpoint("definition-opened")?;

    // Back returns to the call, Forward to the definition again.
    ui.press("alt-left")?;
    ui.expect_selected(&main_tab, true)?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 30")?;
    ui.press("alt-right")?;
    ui.wait_for("the greeter library again", in_greeter)?;

    // From the definition, find the call on its new, unsaved line.
    let call = |cells: &str| {
        cells.starts_with("greeting\treference\t") && cells.ends_with("app/src/main.rs:3:29")
    };
    until_answered(
        ui,
        |ui| choose(ui, "go", "references"),
        |snapshot| has_row(snapshot, NAVIGATION_ROW, call),
    )?;
    ui.expect_selected(NAVIGATION_TAB, true)?;
    let reference = row_where(ui, NAVIGATION_ROW, call)?;
    ui.click(&reference)?;
    ui.expect_selected(&main_tab, true)?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 29")?;
    ui.checkpoint("unsaved-reference-opened")?;

    let mark = ui.trace_mark()?;
    until_answered(
        ui,
        |ui| ui.press("shift-f12"),
        |snapshot| has_row(snapshot, NAVIGATION_ROW, call),
    )?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.shift-f12"),
            ("command.executed", "language-server.references"),
        ],
    )?;
    ui.checkpoint("references-listed")?;
    let declaration = row_where(ui, NAVIGATION_ROW, |cells| {
        cells.ends_with("greeter/src/lib.rs:1:8")
    })?;
    ui.click(&declaration)?;
    ui.wait_for("the greeter library at its declaration", in_greeter)?;
    let reference = row_where(ui, NAVIGATION_ROW, call)?;
    ui.click(&reference)?;
    ui.expect_selected(&main_tab, true)?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 29")?;
    // A listed result is a jump too.
    ui.press("alt-left")?;
    ui.wait_for("the greeter library before the result", in_greeter)?;
    ui.press("alt-right")?;
    ui.expect_selected(&main_tab, true)?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 29")?;

    until_answered(ui, |ui| choose(ui, "go", "definition"), in_greeter)?;

    // Symbols of the greeter library, then those of `main.rs`.
    let greeting = |cells: &str| cells.starts_with("greeting\tFunction\t");
    until_answered(
        ui,
        |ui| ui.press("ctrl-shift-o"),
        |snapshot| has_row(snapshot, NAVIGATION_ROW, greeting),
    )?;
    ui.click(PROBLEMS_TAB)?;
    ui.expect_selected(NAVIGATION_TAB, false)?;
    ui.click(NAVIGATION_TAB)?;
    ui.expect_selected(NAVIGATION_TAB, true)?;
    // An edit to the library makes its listed symbol outdated.
    ui.click("doc.source")?;
    ui.press("ctrl-end")?;
    ui.type_text("// edited")?;
    let outdated = row_where(ui, NAVIGATION_ROW, |cells| {
        greeting(cells) && cells.ends_with("lib.rs:1 (outdated)")
    })?;
    ui.click(&outdated)?;
    ui.expect_text_contains(
        "status.message",
        "This result does not reflect the current text of lib.rs; run Document Symbols again",
    )?;
    ui.checkpoint("outdated-result-refused")?;

    ui.click(&main_tab)?;
    ui.expect_selected(&main_tab, true)?;
    let main_function = |cells: &str| cells == "main\tFunction\tapp/src/main.rs:2:4";
    until_answered(
        ui,
        |ui| choose(ui, "go", "symbols"),
        |snapshot| has_row(snapshot, NAVIGATION_ROW, main_function),
    )?;
    row_where(ui, NAVIGATION_ROW, |cells| {
        cells == "missing\tModule\tapp/src/main.rs:1:5"
    })?;
    let symbol = row_where(ui, NAVIGATION_ROW, main_function)?;
    ui.click(&symbol)?;
    ui.expect_text_contains("doc.position", "Ln 2, Col 4")?;
    ui.checkpoint("symbol-opened")?;
    read_results_in_the_right_dock(ui)
}

/// Puts Navigation and then Problems in the right dock, which has the width it
/// starts with, and checks that each still shows what its rows are about and
/// opens it. Both end up in the bottom dock again.
fn read_results_in_the_right_dock(ui: &mut Ui<'_>) -> Outcome {
    panes::choose_right_pane_by_keyboard(ui, "language-server.locations", "Navigation")?;
    let symbol = expect_stacked(ui, NAVIGATION_ROW, "app/src/main.rs:1:5")?;
    ui.checkpoint("navigation-on-the-right")?;
    ui.click(&symbol)?;
    ui.expect_text_contains("doc.position", "Ln 1, Col 5")?;
    panes::choose_right_pane_by_keyboard(ui, "projects.problems", "Problems")?;
    ui.expect_present(NAVIGATION_TAB)?;
    let problem = expect_stacked(ui, PROBLEM_ROW, "unresolved module")?;
    ui.checkpoint("problems-on-the-right")?;
    ui.click(&problem)?;
    ui.expect_text_contains("doc.position", "Ln 1, Col 1")?;
    panes::choose_right_pane(ui, "none")?;
    ui.expect_absent("dock.right")?;
    ui.expect_present(PROBLEMS_TAB)
}

/// Waits for a row of the table in the right dock whose top cell contains
/// `text` and spans the dock, above the other cells of its row. Returns the
/// row's element id.
fn expect_stacked(ui: &mut Ui<'_>, rows: &str, text: &str) -> Outcome<String> {
    let cells = rows.replace(".row.", ".stacked.");
    let snapshot = ui.wait_for(&format!("{text:?} in a row of stacked cells"), |snapshot| {
        (snapshot.with_prefix(&cells).iter()).any(|cell| cell.label.contains(text))
    })?;
    let top = (snapshot.with_prefix(&cells).into_iter())
        .find(|cell| cell.label.contains(text))
        .expect("the condition found it");
    let id = top.id.replace(".stacked.", ".row.");
    let dock = snapshot.find("dock.right").ok_or("no right dock")?.bounds;
    let row = snapshot.find(&id).ok_or(format!("no `{id}`"))?.bounds;
    if top.bounds.width < dock.width - 20. || row.height < top.bounds.height * 1.4 {
        return Err(format!(
            "{top:?} does not span {dock:?} at the top of {row:?}"
        ));
    }
    Ok(id)
}

/// Expands macros using the real rust-analyzer.
pub const RUST_MACRO_EXPANSION: &str = "rust-macro-expansion";
/// Drops the Expand Macro menu item click after opening the menu.
pub const DROPPED_MACRO_EXPANSION: &str = "dropped-expand-macro-menu-item";
const EXPANSION_KIND: &str = "rust.macro-expansion";
const MACRO_SOURCE_PATH: &str = "fixtures/rust-policy/src/lib.rs";
const MACRO_SOURCE: &str = "macro_rules! inner { ($n:literal) => { pub const EXPANDED_VALUE: u32 = $n; } }\n\
     macro_rules! outer { ($n:literal) => { inner!($n); } }\n\
     outer!(42);\n\
     generated_macro::generate!();\n\
     fn ordinary() {}\n\
     const ANALYSIS_PROBE: u8 = \"wrong\";\n";

/// Opens the nested macro fixture and edits the call without saving it.
pub fn prepare_macro_expansion(ui: &mut Ui<'_>) -> Outcome {
    wait_for_policy_fixture(ui)?;
    ui.change_file(MACRO_SOURCE_PATH, FileChange::Write(MACRO_SOURCE))?;
    ui.double_click(&project_node("target:rust-policy:lib:rust_policy"))?;
    ui.expect_text_contains("doc.source", "macro_rules! inner")?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.expect_text_contains("doc.diagnostics", "6:")?;
        ui.expect_text(ANALYSIS_STATUS, "Analysis ready")
    })?;
    go_to(ui, "3:10", "Ln 3, Col 10", "outer!(42);")?;
    ui.press("backspace")?;
    ui.type_text("3")?;
    ui.expect_text("doc.save-state", "Modified")?;
    go_to(ui, "3:2", "Ln 3, Col 2", "outer!(43);")?;
    ui.click("menu.code")
}

/// Operates the already-open Code menu and proves the click reached the action.
pub fn choose_macro_expansion(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click("menu.code.expand-macro")?;
    ui.expect_trace(mark, &[("ui.activate", "menu.code.expand-macro")])?;
    expect_macro_expansion(ui).map(drop)
}

fn expect_macro_expansion(ui: &mut Ui<'_>) -> Outcome<(String, String)> {
    let (tab, title) = selected_document(ui, EXPANSION_KIND)?;
    if !title.contains("Expansion of outer!") || !title.ends_with("src/lib.rs:3") {
        return Err(format!("Unexpected macro expansion title: {title}"));
    }
    ui.expect_text_contains("doc.source", "pub const EXPANDED_VALUE")?;
    ui.expect_text_contains("doc.source", "43")?;
    ui.expect_text("doc.language", "rust")?;
    ui.expect_text("doc.save-state", "Macro expansion · Read-only")?;
    Ok((tab, title))
}

fn rust_macro_expansion(ui: &mut Ui<'_>) -> Outcome {
    prepare_macro_expansion(ui)?;
    choose_macro_expansion(ui)?;
    let (expansion, _) = expect_macro_expansion(ui)?;
    ui.expect_painted("doc.source", "Rust keywords", true, keyword_colour)?;
    ui.checkpoint("expanded")?;

    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text("misdirected edit")?;
    ui.press("ctrl-s")?;
    ui.press("ctrl-shift-s")?;
    ui.press("ctrl-home")?;
    expect_macro_expansion(ui)?;
    ui.click("menu.file")?;
    for item in ["save", "save-as"] {
        expect_disabled(ui, "menu.file", item, "This document is not a source file")?;
    }
    ui.press("escape")?;
    ui.expect_file(MACRO_SOURCE_PATH, MACRO_SOURCE)?;
    ui.checkpoint("read-only")?;

    ui.press("ctrl-p")?;
    find_files(ui, "outer!", 0)?;
    ui.checkpoint("file-finder")?;
    ui.press("ctrl-w")?;

    let source = source_tabs(ui)?
        .into_iter()
        .find(|tab| tab.ends_with("src/lib.rs"))
        .ok_or("The originating Rust source tab disappeared")?;
    ui.click(&source)?;
    go_to(ui, "5:4", "Ln 5, Col 4", "fn ordinary() {}")?;
    ui.press("end")?;
    ui.type_text(" // changed")?;
    ui.expect_text_contains("doc.source", "// changed")?;
    ui.click(&expansion)?;
    ui.expect_text("doc.save-state", "Stale macro expansion · Read-only")?;
    ui.expect_text_contains("doc.source", "pub const EXPANDED_VALUE")?;
    ui.checkpoint("stale")?;
    ui.click(&format!("{expansion}.close"))?;
    ui.expect_absent(&expansion)?;

    ui.click(&source)?;
    go_to(ui, "5:5", "Ln 5, Col 5", "fn ordinary() {} // changed")?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-alt-m")?;
    ui.expect_trace(mark, &[("ui.activate", "key.ctrl-alt-m")])?;
    ui.expect_text_contains("status.message", "No macro expansion at the cursor")?;
    ui.expect_absent(&expansion)?;
    ui.checkpoint("no-macro")?;

    go_to(ui, "4:20", "Ln 4, Col 20", "generated_macro::generate!();")?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-alt-m")?;
    ui.expect_trace(mark, &[("ui.activate", "key.ctrl-alt-m")])?;
    ui.expect_text_contains("status.message", "Expansion had errors:")?;
    ui.expect_text_contains(
        "status.message",
        "Procedural macros are disabled by project policy",
    )?;
    let (report, title) = selected_document(ui, EXPANSION_KIND)?;
    if !title.contains("rust-analyzer macro report for generate!")
        || !title.ends_with("src/lib.rs:4")
    {
        return Err(format!("Unexpected macro report title: {title}"));
    }
    ui.expect_text_contains(
        "doc.save-state",
        "May contain diagnostics and generated Rust",
    )?;
    ui.expect_text("doc.language", "")?;
    ui.expect_text_contains("doc.source", "Expansion had errors:")?;
    ui.checkpoint("policy-disabled")?;
    ui.click(&format!("{report}.close"))?;
    ui.expect_absent(&report)?;
    ui.expect_selected(&source, true)?;

    go_to(ui, "3:2", "Ln 3, Col 2", "outer!(43);")?;
    ui.press("ctrl-alt-m")?;
    expect_macro_expansion(ui)?;
    ui.checkpoint("shortcut")
}

/// Browses the module tree of closed library and binary sources.
pub const RUST_MODULE_TREE: &str = "rust-module-tree";
/// Misaims the pointer at the wrong row of the Projects tree.
pub const MISAIMED_MODULE_TREE: &str = "misaimed-module-tree-disclosure";
const MODULE_LIB: &str = "target:module-tree:lib:module_tree";
const MODULE_BIN: &str = "target:module-tree:bin:module-tree";
const LIB_MODULES: &str = "source-trees/target:module-tree:lib:module_tree";
const BIN_MODULES: &str = "source-trees/target:module-tree:bin:module-tree";

/// Positions the pointer target for the module tree disclosure.
pub fn prepare_module_tree(ui: &mut Ui<'_>) -> Outcome {
    ui.click(PROJECTS_TAB)?;
    reveal_project_item(ui, &project_node(MODULE_LIB))
}

/// Discloses the library, proving the pointer reached its crate row.
pub fn expand_module_tree(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    let row = project_node(MODULE_LIB);
    ui.click(&format!("{row}.disclosure"))?;
    ui.expect_trace(
        mark,
        &[(
            "project.source-tree-toggled",
            "p1/target:module-tree:lib:module_tree",
        )],
    )?;
    ui.expect_text(&row, "expanded")
}

fn expect_module_source(ui: &mut Ui<'_>, file: &str, line: &str, position: &str) -> Outcome {
    let suffix = format!("/fixtures/module-tree/src/{file}");
    let caret = format!(" · {position} · ");
    ui.wait_for(&format!("{file} at {position} on {line:?}"), |snapshot| {
        snapshot
            .with_prefix("doc.tab.projects.source:")
            .iter()
            .any(|tab| tab.selected && tab.id.ends_with(&suffix))
            && snapshot
                .text("doc.source")
                .is_some_and(|text| text.contains(line))
            && snapshot
                .text("doc.position")
                .is_some_and(|text| text.contains(&caret))
    })?;
    Ok(())
}

fn rust_module_tree(ui: &mut Ui<'_>) -> Outcome {
    open_project(ui, "module-tree", "module-tree")?;
    ui.expect_selected(PROJECTS_TAB, true)?;
    ui.expect_absent(&project_node("group:Sources"))?;
    ui.expect_absent(&project_node("source-trees"))?;
    ui.expect_text(&project_node(MODULE_LIB), "collapsed")?;
    ui.expect_present(&project_node("target:sibling:test:workspace"))?;
    ui.expect_present(&project_node("target:sibling:example:demo"))?;
    ui.expect_present(&project_node("target:sibling:bench:sample"))?;
    ui.checkpoint("projects-default")?;
    run_module_workspace_bins(ui)?;

    browse_files(ui, ".")?;
    let notes = file_node("workspace-notes.txt");
    reveal_project_item(ui, &notes)?;
    ui.double_click(&notes)?;
    ui.expect_text_contains("doc.source", "Notes for the module workspace.")?;
    ui.checkpoint("files-workspace")?;
    ui.expect_present(&file_node(".gitignore"))?;
    browse_files(ui, "target")?;
    ui.expect_present(&file_node("target/debug"))?;
    expect_files_first_diagnostic(ui)?;

    let lib = project_node(LIB_MODULES);
    let bin = project_node(BIN_MODULES);
    let bin_disclosure = format!("{}.disclosure", project_node(MODULE_BIN));
    reveal_project_item(ui, &project_node(MODULE_BIN))?;
    ui.click(&bin_disclosure)?;
    let executable = format!("{bin}/mod/executable:1");
    reveal_project_item(ui, &executable)?;
    ui.double_click(&executable)?;
    expect_module_source(ui, "main.rs", "mod executable {", "Ln 1, Col 5")?;
    ui.checkpoint("binary-module-opened")?;
    ui.click(&bin_disclosure)?;
    expand_module_tree(ui)?;
    let module = |name: &str| format!("{lib}/mod/{name}:1");
    let inactive = module("disabled_file");
    expect_label(ui, &inactive, "disabled_file (inactive)")?;
    let nested = module("nested");
    reveal_project_item(ui, &nested)?;
    ui.click(&nested)?;
    let deeper = format!("{nested}/deeper:1");
    reveal_project_item(ui, &deeper)?;
    ui.double_click(&deeper)?;
    expect_module_source(ui, "nested/deeper.rs", "pub fn value", "Ln 1, Col 1")?;
    let renamed = module("renamed");
    reveal_project_item(ui, &renamed)?;
    ui.click(&renamed)?;
    ui.right_click(&renamed)?;
    choose_context(
        ui,
        PROJECT_MENU,
        "open-declaration",
        "projects.open-declaration",
    )?;
    expect_module_source(ui, "lib.rs", "pub mod renamed;", "Ln 8, Col 9")?;
    ui.checkpoint("path-module-declaration")?;
    ui.right_click(&renamed)?;
    choose_context(ui, PROJECT_MENU, "open", "projects.open-item")?;
    expect_module_source(
        ui,
        "alternate/implementation.rs",
        "pub mod inside",
        "Ln 1, Col 1",
    )?;
    ui.checkpoint("library-module-hierarchy")?;
    let inside = format!("{renamed}/inside:1");
    reveal_project_item(ui, &inside)?;
    ui.double_click(&inside)?;
    expect_module_source(
        ui,
        "alternate/implementation.rs",
        "pub mod inside",
        "Ln 1, Col 9",
    )?;
    expect_module_diagnostic(ui, &renamed)?;

    let inline = module("inline");
    reveal_project_item(ui, &inline)?;
    ui.click(&inline)?;
    let child = format!("{inline}/child:1");
    reveal_project_item(ui, &child)?;
    ui.double_click(&child)?;
    expect_module_source(ui, "lib.rs", "pub mod child", "Ln 2, Col 13")?;
    let optional = module("optional");
    reveal_project_item(ui, &optional)?;
    ui.click(&optional)?;
    let leaf = format!("{optional}/leaf:1");
    expect_label(ui, &leaf, "leaf (inactive)")?;
    reveal_project_item(ui, &leaf)?;
    ui.double_click(&leaf)?;
    expect_module_source(ui, "lib.rs", "pub mod leaf", "Ln 12, Col 13")?;
    reveal_project_item(ui, &inactive)?;
    ui.click(&inactive)?;
    let hidden = format!("{inactive}/hidden_child:1");
    expect_label(ui, &hidden, "hidden_child (inactive)")?;
    reveal_project_item(ui, &hidden)?;
    ui.double_click(&hidden)?;
    expect_module_source(
        ui,
        "disabled_file.rs",
        "pub mod hidden_child",
        "Ln 1, Col 9",
    )?;
    ui.checkpoint("inactive-external-child")?;
    reveal_project_item(ui, &inactive)?;
    ui.click(&inactive)?;
    ui.right_click(&inactive)?;
    choose_context(ui, PROJECT_MENU, "open", "projects.open-item")?;
    expect_module_source(ui, "lib.rs", "pub mod disabled_file;", "Ln 16, Col 9")?;
    ui.checkpoint("inactive-module-declaration")?;

    page_rust_modules(ui, &nested, &inactive)?;

    replace_source_text(ui, "pub mod updated { pub mod added {} }")?;
    let updated = module("updated");
    reveal_project_item(ui, &updated)?;
    ui.click(&updated)?;
    reveal_project_item(ui, &format!("{updated}/added:1"))?;
    ui.expect_absent(&module("nested"))?;
    ui.expect_absent(&module("inline"))?;
    ui.checkpoint("modules-after-unsaved-edit")
}

fn run_module_workspace_bins(ui: &mut Ui<'_>) -> Outcome {
    for (package, output) in [
        ("module-tree", "root package executable"),
        ("sibling", "sibling package executable"),
    ] {
        let target = project_node(&format!("target:{package}:bin:module-tree"));
        reveal_project_item(ui, &target)?;
        ui.click(&target)?;
        ui.expect_selected(&target, true)?;
        let mark = ui.trace_mark()?;
        ui.press("f6")?;
        ui.expect_trace(
            mark,
            &[("ui.key_down", "f6"), ("command.executed", "projects.run")],
        )?;
        expect_task(ui, "Run bin module-tree: succeeded")?;
        expect_build_line(ui, &format!("cargo run -p {package} --bin module-tree"))?;
        expect_build_line(ui, output)?;
    }
    ui.checkpoint("scoped-cargo-run")
}

fn add_missing_module(ui: &mut Ui<'_>) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.type_text("mod missing;")?;
    ui.press("enter")?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.expect_text_contains("doc.diagnostics", "unresolved module")
    })
}

fn remove_missing_module(ui: &mut Ui<'_>) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.press("shift-down")?;
    ui.press("backspace")
}

fn expect_files_first_diagnostic(ui: &mut Ui<'_>) -> Outcome {
    browse_files(ui, "src/alternate")?;
    let file = file_node("src/alternate/implementation.rs");
    reveal_project_item(ui, &file)?;
    ui.double_click(&file)?;
    expect_module_source(
        ui,
        "alternate/implementation.rs",
        "pub mod inside",
        "Ln 1, Col 1",
    )?;
    add_missing_module(ui)?;
    expect_error_badge(ui, &file)?;
    ui.checkpoint("files-first-diagnostic")?;

    // Projects opens the crate to show the active file. Closing it leaves the
    // crate's own badge.
    prepare_module_tree(ui)?;
    let module = project_node(&format!("{LIB_MODULES}/mod/renamed:1"));
    ui.expect_selected(&module, true)?;
    expect_error_badge(ui, &module)?;
    ui.click(&format!("{}.disclosure", project_node(MODULE_LIB)))?;
    ui.expect_text(&project_node(MODULE_LIB), "collapsed")?;
    ui.expect_text(&project_node(MODULE_BIN), "collapsed")?;
    expect_crate_diagnostic(ui)?;
    ui.expect_text_contains("doc.diagnostics", "unresolved module")?;
    ui.checkpoint("collapsed-crate-from-files")?;
    remove_missing_module(ui)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.wait_for("the crate error to clear", |snapshot| {
            snapshot
                .find(&project_node(MODULE_LIB))
                .is_some_and(|row| row.label == "lib module_tree")
        })
        .map(drop)
    })
}

fn expect_crate_diagnostic(ui: &mut Ui<'_>) -> Outcome {
    expect_error_badge(ui, &project_node(MODULE_LIB))?;
    let binary = ui.visible(&project_node(MODULE_BIN))?;
    if binary.label != "bin module-tree" {
        return Err(format!(
            "the unrelated binary has a diagnostic badge: {}",
            binary.label
        ));
    }
    Ok(())
}

fn expect_module_diagnostic(ui: &mut Ui<'_>, module: &str) -> Outcome {
    let (document, _) = selected_document(ui, "projects.source")?;
    add_missing_module(ui)?;
    expect_error_badge(ui, module)?;
    expect_error_badge(ui, &project_node(MODULE_LIB))?;
    reveal_project_item(ui, &project_node(MODULE_LIB))?;
    ui.click(&format!("{}.disclosure", project_node(MODULE_LIB)))?;
    ui.expect_absent(module)?;
    expect_crate_diagnostic(ui)?;
    ui.checkpoint("crate-diagnostic")?;

    browse_files(ui, "src")?;
    expect_error_badge(ui, &file_node("src/alternate"))?;
    browse_files(ui, "src/alternate")?;
    let file = file_node("src/alternate/implementation.rs");
    expect_error_badge(ui, &file)?;
    reveal_project_item(ui, &file)?;
    ui.double_click(&file)?;
    ui.expect_selected(&document, true)?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.checkpoint("files-diagnostic")?;
    remove_missing_module(ui)?;
    ui.click(PROJECTS_TAB)?;
    ui.expect_selected(module, true)
}

fn expect_error_badge(ui: &mut Ui<'_>, id: &str) -> Outcome {
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.wait_for(&format!("an error badge on `{id}`"), |snapshot| {
            snapshot
                .find(id)
                .is_some_and(|node| node.label.ends_with(" [error]"))
        })
        .map(drop)
    })
}

/// Crosses the row budget with a collapsed inactive subtree so the continuation
/// stays reachable beside it in the Projects tree.
fn page_rust_modules(ui: &mut Ui<'_>, nested: &str, inactive: &str) -> Outcome {
    ui.change_file(
        "fixtures/module-tree/src/nested/resumed.rs",
        FileChange::Write("pub mod beyond {}\n"),
    )?;
    let mut source = String::from("pub mod deeper;\npub mod resumed;\n#[cfg(any())] mod bulk {\n");
    for index in 0..1024 {
        use std::fmt::Write;
        writeln!(source, "mod part{index} {{}}").expect("writing to a String cannot fail");
    }
    source.push('}');
    ui.change_file(
        "fixtures/module-tree/src/nested/mod.rs",
        FileChange::Replace(&source),
    )?;
    let resumed = format!("{nested}/resumed:1");
    reveal_project_item(ui, &resumed)?;
    ui.click(&resumed)?;
    let more = format!("{resumed}/more");
    reveal_project_item(ui, &more)?;
    ui.double_click(&more)?;
    let beyond = project_node(&format!("{LIB_MODULES}/mod/beyond:1"));
    reveal_project_item(ui, &beyond)?;
    ui.checkpoint("continued-module-tree")?;
    let back = project_node(&format!("{LIB_MODULES}/back"));
    reveal_project_item(ui, &back)?;
    ui.double_click(&back)?;
    reveal_project_item(ui, inactive)
}

/// Native navigation through the active document's Outline.
pub const RUST_OUTLINE: &str = "rust-outline";
/// Keyboard fault applied to the Outline shortcut.
pub const DROPPED_OUTLINE_SHORTCUT: &str = "dropped-outline-shortcut";
const OUTLINE_TAB: &str = "dock.left-lower.tab.language-server.outline";
const OUTLINE_ROW: &str = "view.language-server.outline.node.";

fn rust_outline(ui: &mut Ui<'_>) -> Outcome {
    let main = select_workspace_main(ui)?;
    let main = format!("doc.tab.projects.source:{main}");
    ui.double_click(&project_node("target:greeter:lib:greeter"))?;
    ui.expect_text_contains("doc.source", "pub fn greeting")?;
    let (library, _) = selected_document(ui, "projects.source")?;
    browse_files(ui, ".")?;
    ui.double_click(&file_node("Cargo.toml"))?;
    ui.expect_text_contains("doc.source", "[workspace]")?;
    let (manifest, _) = selected_document(ui, "projects.source")?;
    ui.click(&main)?;
    ui.click("doc.source")?;

    // Showing Outline shows the left dock, with Projects above it.
    ui.click(PROJECTS_TAB)?;
    ui.press("ctrl-b")?;
    ui.expect_absent(OUTLINE_TAB)?;
    let mark = ui.trace_mark()?;
    ui.click("menu.view")?;
    ui.expect_present("menu.view.outline")?;
    ui.checkpoint("outline-menu")?;
    ui.click("menu.view.outline")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.view.outline"),
            ("layout.changed", "left 230 shown"),
        ],
    )?;
    ui.expect_selected(OUTLINE_TAB, true)?;
    ui.expect_selected(PROJECTS_TAB, true)?;
    outline_row(ui, "main")?;
    ui.click("doc.source")?;

    ui.press("ctrl-end")?;
    ui.type_text("mod outline_fixture { fn outline_inner() {} }")?;
    ui.expect_text("doc.save-state", "Modified")?;
    let parent = outline_row(ui, "outline_fixture")?;
    let child = outline_row(ui, "outline_inner")?;
    ui.expect_focused("doc.source")?;
    ui.checkpoint("outline-after-edit")?;
    let mark = ui.trace_mark()?;
    ui.click(&child)?;
    ui.expect_trace(
        mark,
        &[("ui.mouse_down", ""), ("outline.revealed", "outline_inner")],
    )?;
    ui.expect_text_contains("doc.position", "Ln 4, Col 26")?;
    ui.expect_selected(&child, true)?;
    ui.expect_selected(&parent, false)?;
    ui.checkpoint("outline-child-selected")?;

    ui.click(&parent)?;
    ui.expect_text_contains("doc.position", "Ln 4, Col 5")?;
    ui.expect_selected(&parent, true)?;
    ui.expect_focused("doc.source")?;
    ui.press_repeatedly("right", 21)?;
    ui.expect_selected(&child, true)?;
    follow_caret_in_outline(ui)?;

    // Projects opens a source while Outline stays in view and follows it.
    let source = project_node("target:greeter:lib:greeter");
    reveal_project_item(ui, &source)?;
    ui.double_click(&source)?;
    ui.expect_selected(&library, true)?;
    ui.expect_selected(PROJECTS_TAB, true)?;
    outline_row(ui, "greeting")?;
    ui.expect_absent(&child)?;
    ui.checkpoint("outline-other-tab")?;
    ui.click(&manifest)?;
    ui.expect_text("view.language-server.outline.empty", "No language server")?;
    ui.expect_count(OUTLINE_ROW, 0)?;
    ui.checkpoint("outline-unserved")?;

    // The shortcut hides Outline alone, and shows it for the file open then.
    toggle_outline_by_shortcut(ui, false)?;
    ui.expect_selected(PROJECTS_TAB, true)?;
    ui.checkpoint("outline-hidden")?;
    ui.click(&main)?;
    ui.click("doc.source")?;
    toggle_outline_by_shortcut(ui, true)?;
    outline_row(ui, "outline_inner")?;
    ui.expect_focused("doc.source")?;
    ui.checkpoint("outline-shortcut")
}

/// Adds more symbols than Outline has room for below Projects, and checks that
/// the caret's symbol is in view wherever the caret goes.
fn follow_caret_in_outline(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-end")?;
    // An empty line above the first of them belongs to no symbol.
    ui.press("enter")?;
    for row in 1..=12 {
        ui.press("enter")?;
        ui.type_text(&format!("struct Row{row};"))?;
        // Every key sends an edit through a bounded queue. Typing on while
        // rust-analyzer is busy could fill it.
        outline_row(ui, &format!("Row{row}"))?;
    }
    ui.press("left")?;
    expect_outline_follows(ui, "Row12")?;
    ui.checkpoint("outline-follows-down")?;
    ui.press("ctrl-home")?;
    expect_outline_follows(ui, "main")?;
    ui.checkpoint("outline-follows-up")?;

    // After looking elsewhere in the list, the next caret move returns to the
    // symbol, even within it.
    look_past_in_outline(ui, "main")?;
    ui.press("right")?;
    expect_outline_follows(ui, "main")?;

    // So does leaving the symbol and coming back to the same place.
    let first = outline_row(ui, "Row1")?;
    ui.click(&first)?;
    ui.press("home")?;
    ui.expect_text_contains("doc.position", "Ln 6, Col 1")?;
    expect_outline_follows(ui, "Row1")?;
    look_past_in_outline(ui, "Row1")?;
    ui.press("up")?;
    ui.expect_text_contains("doc.position", "Ln 5, Col 1")?;
    ui.wait_for("no symbol selected in Outline", |snapshot| {
        (snapshot.with_prefix(OUTLINE_ROW).iter()).all(|row| !row.selected)
    })?;
    ui.press("down")?;
    ui.expect_text_contains("doc.position", "Ln 6, Col 1")?;
    expect_outline_follows(ui, "Row1")?;
    ui.checkpoint("outline-follows-back")
}

/// Scrolls Outline down with the wheel until the symbol `name` is cut off or
/// out of view.
fn look_past_in_outline(ui: &mut Ui<'_>, name: &str) -> Outcome {
    let list = ui.visible("dock.left-lower")?.bounds.center();
    ui.scroll_at(list, 5)?;
    ui.wait_for(&format!("Outline scrolled past {name}"), |snapshot| {
        !outline_shows(snapshot, name)
    })
    .map(drop)
}

/// Whether Outline has the symbol `name` selected and wholly in view.
fn outline_shows(snapshot: &UiSnapshot, name: &str) -> bool {
    (snapshot.with_prefix(OUTLINE_ROW).iter()).any(|row| {
        let whole = (row.visible).is_some_and(|seen| seen.height >= row.bounds.height - 0.5);
        row.label == name && row.selected && whole
    })
}

fn expect_outline_follows(ui: &mut Ui<'_>, name: &str) -> Outcome {
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.wait_for(
            &format!("{name} selected and in view in Outline"),
            |snapshot| outline_shows(snapshot, name),
        )
        .map(drop)
    })?;
    ui.expect_selected(PROJECTS_TAB, true)
}

/// Hides Outline or shows it again with its shortcut.
pub fn toggle_outline_by_shortcut(ui: &mut Ui<'_>, shown: bool) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-alt-u")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.ctrl-alt-u"),
            ("command.executed", "language-server.show-outline"),
        ],
    )?;
    if shown {
        ui.expect_selected(OUTLINE_TAB, true)
    } else {
        ui.expect_absent(OUTLINE_TAB)
    }
}

fn outline_row(ui: &mut Ui<'_>, name: &str) -> Outcome<String> {
    let row = |node: &&retrowork_workbench::semantics::UiNode| node.label == name;
    let snapshot = ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.wait_for(&format!("Outline symbol {name}"), |snapshot| {
            snapshot.with_prefix(OUTLINE_ROW).iter().any(row)
        })
    })?;
    Ok(snapshot
        .with_prefix(OUTLINE_ROW)
        .into_iter()
        .find(row)
        .expect("the condition found the symbol")
        .id
        .clone())
}

/// Native cursor and workspace navigation against the Rust fixture.
pub const RUST_SYMBOL_NAVIGATION: &str = "rust-analyzer-symbol-navigation";
const SYMBOL_FILTER: &str = "view.language-server.locations.filter";

fn rust_symbol_navigation(ui: &mut Ui<'_>) -> Outcome {
    prepare_rust_symbol_navigation(ui)?;
    navigate_rust_symbols(ui)
}

/// Opens the app's source with its server ready before keyboard input is tested.
pub fn prepare_rust_symbol_navigation(ui: &mut Ui<'_>) -> Outcome {
    ui.double_click(&project_node("target:app:bin:app"))?;
    wait_for_rust_symbol_navigation(ui)
}

/// Waits for the active fixture source to have a serving workspace.
pub fn wait_for_rust_symbol_navigation(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_text_contains("doc.source", "fn main() {")?;
    ui.click(LANGUAGE_SERVERS_TAB)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "1", "0")
    })?;
    ui.click("doc.source")
}

/// Uses the Go menu, the workspace filter and the Navigation result rows.
pub fn navigate_rust_symbols(ui: &mut Ui<'_>) -> Outcome {
    let file = "greeter/src/navigation.rs";
    let target = |cells: &str| {
        cells.starts_with("navigation_target\tFunction\t")
            && (cells.ends_with("navigation.rs:24") || cells.ends_with("navigation.rs:24:4"))
    };
    let mark = ui.trace_mark()?;
    ui.press("ctrl-t")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.ctrl-t"),
            ("command.executed", "language-server.workspace-symbols"),
        ],
    )?;
    ui.expect_focused(SYMBOL_FILTER)?;
    until_answered(
        ui,
        |ui| {
            ui.press("ctrl-a")?;
            ui.press("backspace")?;
            ui.type_text("navigation_targ")
        },
        |snapshot| has_row(snapshot, NAVIGATION_ROW, target),
    )?;
    ui.type_text("et")?;
    ui.expect_text(SYMBOL_FILTER, "navigation_target")?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.expect_text_contains(
            "view.language-server.locations.summary",
            "matching `navigation_target`",
        )
    })?;
    ui.checkpoint("workspace-symbols-live")?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.position", "Ln 24, Col 4")?;
    ui.expect_text_contains("doc.source", "fn navigation_target")?;

    go_to_position(ui, "25:6", "Ln 25, Col 6")?;
    until_answered(
        ui,
        |ui| choose(ui, "go", "type-definition"),
        |snapshot| {
            snapshot
                .text("doc.position")
                .is_some_and(|text| text.contains("Ln 5, Col 12"))
        },
    )?;
    ui.checkpoint("type-definition-opened")?;

    go_to_position(ui, "9:9", "Ln 9, Col 9")?;
    until_answered(
        ui,
        |ui| choose(ui, "go", "declaration"),
        |snapshot| {
            snapshot
                .text("doc.position")
                .is_some_and(|text| text.contains("Ln 2, Col 8"))
        },
    )?;
    ui.checkpoint("declaration-opened")?;

    go_to_position(ui, "1:12", "Ln 1, Col 12")?;
    let implementation = |cells: &str, line| {
        cells.starts_with("NavigationAction\timplementation\t")
            && cells.contains(&format!("navigation.rs:{line}:"))
    };
    until_answered(
        ui,
        |ui| choose(ui, "go", "implementations"),
        |snapshot| {
            has_row(snapshot, NAVIGATION_ROW, |cells| implementation(cells, 8))
                && has_row(snapshot, NAVIGATION_ROW, |cells| implementation(cells, 14))
        },
    )?;
    ui.checkpoint("implementations-listed")?;
    let row = row_where(ui, NAVIGATION_ROW, |cells| implementation(cells, 14))?;
    ui.click(&row)?;
    ui.expect_text_contains("doc.position", "Ln 14, Col ")?;

    go_to_position(ui, "24:5", "Ln 24, Col 5")?;
    let caller = |cells: &str| {
        cells.starts_with("navigation_entry\tincoming call\t")
            && cells.ends_with("navigation.rs:28:8")
    };
    let callee = |cells: &str| {
        cells.starts_with("navigation_leaf\toutgoing call\t")
            && cells.ends_with("navigation.rs:20:4")
    };
    until_answered(
        ui,
        |ui| choose(ui, "go", "call-hierarchy"),
        |snapshot| {
            has_row(snapshot, NAVIGATION_ROW, caller) && has_row(snapshot, NAVIGATION_ROW, callee)
        },
    )?;
    ui.checkpoint("call-hierarchy-listed")?;
    let row = row_where(ui, NAVIGATION_ROW, caller)?;
    ui.click(&row)?;
    ui.expect_text_contains("doc.position", "Ln 28, Col 8")?;
    let row = row_where(ui, NAVIGATION_ROW, callee)?;
    ui.click(&row)?;
    ui.expect_text_contains("doc.position", "Ln 20, Col 4")?;

    ui.click("menu.go")?;
    for item in [
        "declaration",
        "type-definition",
        "implementations",
        "call-hierarchy",
        "workspace-symbols",
    ] {
        ui.expect_present(&format!("menu.go.{item}"))?;
    }
    ui.checkpoint("go-navigation-menu")?;
    ui.click("menu.go.workspace-symbols")?;
    ui.expect_focused(SYMBOL_FILTER)?;
    ui.expect_text(SYMBOL_FILTER, "")?;
    ui.click(SYMBOL_FILTER)?;
    ui.type_text("navigation_entry")?;
    let row = row_where(ui, NAVIGATION_ROW, |cells| {
        cells.starts_with("navigation_entry\tFunction\t") && cells.ends_with("navigation.rs:28:8")
    })?;
    ui.click(&row)?;
    ui.expect_text_contains("doc.position", "Ln 28, Col 8")?;
    let (tab, _) = selected_document(ui, "projects.source")?;
    if !tab.ends_with(file) {
        return Err(format!("the symbol opened the wrong file: {tab}"));
    }
    ui.checkpoint("workspace-symbol-opened")
}

/// Scenario for accepting a Rust completion that adds an import.
pub const RUST_COMPLETION_IMPORT: &str = "rust-completion-import";
/// Negative control that drops the click accepting the completion.
pub const DROPPED_COMPLETION_PICK: &str = "dropped-pointer-accepting-rust-completion";
/// Workbench probe for the list at the caret.
pub const SOURCE_CHOICES: &str = "source.choices";
/// Prefix of the probes for visible completion rows.
pub const COMPLETION_ROW: &str = "source.choices.row.";
const COMPLETION_SOURCE: &str = "fn main() {\n    let _: Option<WorkspaceImportMar> = None;\n}\n";
const COMPLETION_LINE_PREFIX: &str = "    let _: Option<";
const IMPORT_TYPE: &str = "WorkspaceImportMarker";
const OTHER_IMPORT_TYPE: &str = "WorkspaceImportMarkerExtra";
const GREETER_LIB: &str = "fixtures/workspace/greeter/src/lib.rs";

/// Drives the same import completion through keyboard and pointer input.
pub fn rust_completion_import(ui: &mut Ui<'_>) -> Outcome {
    prepare_rust_completion_import(ui)?;
    ui.wait_for(
        "completion immediately below the source caret",
        |snapshot| {
            snapshot
                .find(SOURCE_CHOICES)
                .zip(snapshot.find("doc.caret"))
                .is_some_and(|(list, caret)| {
                    (list.bounds.x - caret.bounds.x).abs() < 4.
                        && (list.bounds.y - (caret.bounds.y + caret.bounds.height)).abs() < 4.
                })
        },
    )?;
    ui.checkpoint("import-offered")?;
    ui.press("escape")?;
    ui.expect_absent(SOURCE_CHOICES)?;
    request_rust_completion_import(ui)?;
    ui.click("doc.position")?;
    ui.expect_absent(SOURCE_CHOICES)?;
    expect_source(ui, COMPLETION_SOURCE)?;
    ui.checkpoint("list-dismissed")?;

    request_rust_completion_import(ui)?;
    ui.expect_selected(&format!("{COMPLETION_ROW}0"), true)?;
    ui.press("down")?;
    ui.expect_selected(&format!("{COMPLETION_ROW}1"), true)?;
    ui.press("up")?;
    ui.expect_selected(&format!("{COMPLETION_ROW}0"), true)?;
    let mark = ui.trace_mark()?;
    ui.press("tab")?;
    ui.expect_trace(mark, &[("ui.key_down", "tab")])?;
    expect_import_at_caret(ui, IMPORT_TYPE)?;
    ui.checkpoint("keyboard-import-applied")?;
    expect_source(ui, &imported_source(IMPORT_TYPE))?;
    ui.press("ctrl-z")?;
    expect_source(ui, COMPLETION_SOURCE)?;

    request_rust_completion_import(ui)?;
    accept_import_by_pointer(ui)?;
    ui.checkpoint("import-applied")?;
    expect_source(ui, &imported_source(OTHER_IMPORT_TYPE))?;
    ui.checkpoint("import-source")?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-z")?;
    ui.expect_trace(mark, &[("ui.key_down", "ctrl-z")])?;
    expect_source(ui, COMPLETION_SOURCE)?;
    ui.checkpoint("import-undone")?;

    // Discard the library draft using editor undo, after proving it was never saved.
    ui.double_click(&project_node("target:greeter:lib:greeter"))?;
    ui.click("doc.source")?;
    ui.press("ctrl-end")?;
    ui.press("home")?;
    ui.press("shift-end")?;
    ui.press("backspace")?;
    ui.expect_text("doc.save-state", "Saved")
}

/// Adds two public types in the open dependency buffer and asks from the app.
pub fn prepare_rust_completion_import(ui: &mut Ui<'_>) -> Outcome {
    let library = ui.read_file(GREETER_LIB)?;
    ui.change_file(
        "fixtures/workspace/app/src/main.rs",
        FileChange::Write(COMPLETION_SOURCE),
    )?;
    ui.double_click(&project_node("target:greeter:lib:greeter"))?;
    ui.click("doc.source")?;
    ui.press("ctrl-end")?;
    let added = format!("pub struct {IMPORT_TYPE}; pub struct {OTHER_IMPORT_TYPE};");
    ui.type_text(&added)?;
    ui.expect_text("doc.source", &added)?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.expect_file(GREETER_LIB, &library)?;
    ui.checkpoint("unsaved-dependency")?;
    select_workspace_main(ui)?;
    ui.expect_absent(SOURCE_CHOICES)?;
    request_rust_completion_import(ui)
}

fn is_import_completion(label: &str, name: &str) -> bool {
    label.split([' ', '(']).next() == Some(name) && label.contains("greeter")
}

fn request_rust_completion_import(ui: &mut Ui<'_>) -> Outcome {
    place_cursor(
        ui,
        2,
        COMPLETION_LINE_PREFIX.len() + "WorkspaceImportMar".len() + 1,
    )?;
    let complete = Control::new("ctrl-space", "complete", "complete");
    assist_until(ui, &complete, true, |snapshot| {
        snapshot
            .find(&format!("{COMPLETION_ROW}0"))
            .is_some_and(|node| {
                node.visible.is_some() && is_import_completion(&node.label, IMPORT_TYPE)
            })
            && snapshot
                .find(&format!("{COMPLETION_ROW}1"))
                .is_some_and(|node| {
                    node.visible.is_some() && is_import_completion(&node.label, OTHER_IMPORT_TYPE)
                })
    })
}

fn reveal_import_completion(ui: &mut Ui<'_>, matches: fn(&str) -> bool) -> Outcome {
    let complete = Control::new("ctrl-space", "complete", "complete");
    assist_until(ui, &complete, true, |snapshot| {
        visible_source_choice(snapshot, matches).is_some()
    })
}

fn visible_source_choice(snapshot: &UiSnapshot, matches: impl Fn(&str) -> bool) -> Option<&str> {
    snapshot
        .with_prefix(COMPLETION_ROW)
        .into_iter()
        .find(|node| node.visible.is_some() && matches(&node.label))
        .map(|node| node.id.as_str())
}

fn greeting_completion(snapshot: &UiSnapshot) -> bool {
    visible_source_choice(snapshot, |label| label.starts_with("greeting")).is_some()
}

fn source_choice_row(ui: &mut Ui<'_>, matches: impl Fn(&str) -> bool) -> Outcome<String> {
    let snapshot = ui.wait_for("a visible source choice", |snapshot| {
        visible_source_choice(snapshot, &matches).is_some()
    })?;
    Ok(visible_source_choice(&snapshot, matches)
        .expect("the matching row is visible")
        .to_owned())
}

fn accept_import_by_pointer(ui: &mut Ui<'_>) -> Outcome {
    let row = source_choice_row(ui, |label| is_import_completion(label, OTHER_IMPORT_TYPE))?;
    ui.click(&row)?;
    expect_import_at_caret(ui, OTHER_IMPORT_TYPE)
}

fn imported_source(name: &str) -> String {
    format!(
        "use greeter::{name};\n\n{}",
        COMPLETION_SOURCE.replace("WorkspaceImportMar>", &format!("{name}>"))
    )
}

fn expect_import_at_caret(ui: &mut Ui<'_>, name: &str) -> Outcome {
    ui.expect_text_contains("status.message", &format!("Applied `{name}"))?;
    ui.expect_absent(SOURCE_CHOICES)?;
    ui.expect_focused("doc.source")?;
    ui.expect_text_contains("doc.source", &format!("Option<{name}>"))?;
    ui.expect_text_contains(
        "doc.position",
        &format!(
            "Ln 4, Col {} ·",
            COMPLETION_LINE_PREFIX.len() + name.len() + 1
        ),
    )
}

/// Accepts the row under the pointer and checks the exact source, including its import.
pub fn accept_rust_completion_import(ui: &mut Ui<'_>) -> Outcome {
    accept_import_by_pointer(ui)?;
    expect_source(ui, &imported_source(OTHER_IMPORT_TYPE))
}

/// Native scenario for extracting a function from a Rust selection.
pub const RUST_EXTRACT_FUNCTION: &str = "rust-extract-function";
/// Negative control that drops the explicit Code Actions shortcut.
pub const DROPPED_EXTRACT_SHORTCUT: &str = "dropped-keyboard-extracting-rust-function";
const EXTRACT_SOURCE: &str =
    "fn main() {\n    let label = \"café\";\n    println!(\"{label}\");\n}\n";
const EXTRACT_SELECTION: &str = "let label = \"café\";\n    println!(\"{label}\");";

fn rust_extract_function(ui: &mut Ui<'_>) -> Outcome {
    prepare_rust_extraction(ui)?;
    ui.checkpoint("statements-selected")?;
    request_rust_extraction(ui)?;
    ui.checkpoint("extract-offered")?;

    ui.expect_text("doc.selection", EXTRACT_SELECTION)?;
    ui.press("escape")?;
    ui.expect_absent(SOURCE_CHOICES)?;
    ui.expect_text("doc.selection", EXTRACT_SELECTION)?;
    request_rust_extraction(ui)?;
    pick_source_choice(ui, is_extract_function)?;
    ui.expect_text("doc.selection", EXTRACT_SELECTION)?;
    ui.click(EDIT_APPLY)?;
    ui.expect_text_contains("status.message", "Applied `Extract into")?;
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    let expected = format!(
        "fn main() {{\n    fun_name();\n}}\n\nfn fun_name() {{\n    {EXTRACT_SELECTION}\n}}\n"
    );
    ui.expect_text("doc.selection", &expected)?;
    ui.checkpoint("function-extracted")?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-z")?;
    ui.expect_trace(mark, &[("ui.key_down", "ctrl-z")])?;
    ui.press("ctrl-a")?;
    ui.expect_text("doc.selection", EXTRACT_SOURCE)?;
    ui.checkpoint("source-restored")
}

/// Opens the extraction fixture and reverse-drags across the two statements.
pub fn prepare_rust_extraction(ui: &mut Ui<'_>) -> Outcome {
    ui.change_file(
        "fixtures/workspace/app/src/main.rs",
        FileChange::Write(EXTRACT_SOURCE),
    )?;
    select_workspace_main(ui)?;
    enlarge_bottom_dock(ui, 65.)?;
    ui.click(LANGUAGE_SERVERS_TAB)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "1", "0")
    })?;
    ui.click("doc.source")?;
    let start = caret_at(ui, 2, 5)?;
    let end = caret_at(ui, 3, 25)?;
    let mark = ui.trace_mark()?;
    ui.drag(end, start)?;
    ui.expect_text("doc.selection", EXTRACT_SELECTION)?;
    ui.expect_text_contains("doc.position", "Ln 2, Col 5")?;
    ui.expect_selected(ASSISTANCE_TAB, false)?;
    ui.expect_no_trace(mark, "command.executed")
}

fn is_extract_function(line: &str) -> bool {
    line.split("  ")
        .next()
        .is_some_and(|title| title.eq_ignore_ascii_case("Extract into Function"))
}

/// Invokes Code Actions on the prepared selection and waits for the extract choice.
pub fn request_rust_extraction(ui: &mut Ui<'_>) -> Outcome {
    request_code_action(ui, true, is_extract_function)
}

fn request_code_action(ui: &mut Ui<'_>, keyboard: bool, matches: impl Fn(&str) -> bool) -> Outcome {
    let actions = Control::new("alt-enter", "code-actions", "code-actions");
    assist_until(ui, &actions, keyboard, |snapshot| {
        visible_source_choice(snapshot, &matches).is_some()
    })
}

fn pick_source_choice(ui: &mut Ui<'_>, matches: impl Fn(&str) -> bool) -> Outcome {
    let row = source_choice_row(ui, matches)?;
    let mark = ui.trace_mark()?;
    ui.click(&row)?;
    ui.expect_trace(mark, &[("ui.activate", &row)])
}

/// Native scenario for completing a trait implementation and an enum match.
pub const RUST_MISSING_ITEMS: &str = "rust-missing-items";
/// Negative control that drops selection of the match assist.
pub const DROPPED_MATCH_ACTION: &str = "dropped-pointer-selecting-match-assist";
const MISSING_SOURCE: &str = include_str!("../../../fixtures/rust-assists/missing.rs");
const TRAIT_ACTION: &str = "Implement missing members";
const MATCH_ACTION: &str = "Add 2 missing match arms";

fn is_match_action(label: &str) -> bool {
    label == MATCH_ACTION
}

fn rust_missing_items(ui: &mut Ui<'_>) -> Outcome {
    prepare_rust_missing_items(ui)?;
    request_code_action(ui, true, |label| label == TRAIT_ACTION)?;
    ui.wait_for(
        "Code Actions immediately below the source caret",
        |snapshot| {
            snapshot
                .find(SOURCE_CHOICES)
                .zip(snapshot.find("doc.caret"))
                .is_some_and(|(list, caret)| {
                    list.label == "Code Actions"
                        && (list.bounds.x - caret.bounds.x).abs() < 4.
                        && (list.bounds.y - (caret.bounds.y + caret.bounds.height)).abs() < 4.
                })
        },
    )?;
    ui.checkpoint("trait-actions")?;
    ui.press("escape")?;
    ui.expect_absent(SOURCE_CHOICES)?;
    ui.expect_absent(EDIT_APPLY)?;
    ui.expect_focused("doc.source")?;
    ui.expect_text_contains("doc.position", "Ln 5, Col 7 ·")?;
    expect_source(ui, MISSING_SOURCE)?;
    ui.checkpoint("actions-dismissed")?;

    go_to_position(ui, "5:7", "Ln 5, Col 7")?;
    request_code_action(ui, true, |label| label == TRAIT_ACTION)?;
    let row = source_choice_row(ui, |label| label == TRAIT_ACTION)?;
    let index = row[COMPLETION_ROW.len()..]
        .parse::<usize>()
        .map_err(|error| error.to_string())?;
    ui.press_repeatedly("down", index)?;
    ui.expect_selected(&row, true)?;
    let mark = ui.trace_mark()?;
    ui.press("enter")?;
    ui.expect_trace(mark, &[("ui.key_down", "enter")])?;
    let trait_filled = MISSING_SOURCE.replace(
        "        42\n    }",
        "        42\n    }\n\n    fn convert(&self, value: u32) -> u32 {\n        todo!()\n    }",
    );
    preview_missing_items(
        ui,
        ["trait-preview", "trait-applied", "trait-undone"],
        TRAIT_ACTION,
        MISSING_SOURCE,
        &trait_filled,
    )?;
    go_to_position(ui, "5:7", "Ln 5, Col 7")?;
    request_code_action(ui, true, |label| label == TRAIT_ACTION)?;
    pick_source_choice(ui, |label| label == TRAIT_ACTION)?;
    ui.click(EDIT_APPLY)?;
    ui.expect_text_contains("status.message", "Applied `Implement missing members")?;

    request_match_action(ui)?;
    ui.checkpoint("match-actions")?;
    pick_match_action(ui)?;
    let completed = trait_filled.replace(
        "        Mode::Read => println!(\"keep this arm\"),",
        "        Mode::Read => println!(\"keep this arm\"),\n        Mode::Write => todo!(),\n        Mode::Append => todo!(),",
    );
    preview_missing_items(
        ui,
        ["match-preview", "match-applied", "match-undone"],
        MATCH_ACTION,
        &trait_filled,
        &completed,
    )?;
    request_match_action(ui)?;
    pick_match_action(ui)?;
    ui.click(EDIT_APPLY)?;
    ui.expect_text_contains("status.message", &format!("Applied `{MATCH_ACTION}`"))?;
    expect_source(ui, &completed)?;

    go_to_position(ui, "22:10", "Ln 22, Col 10")?;
    let actions = Control::new("alt-enter", "code-actions", "code-actions");
    assist_until(ui, &actions, true, |snapshot| {
        visible_source_choice(snapshot, |label| label.contains("missing match arm")).is_none()
    })?;
    ui.press("escape")?;
    ui.expect_absent(EDIT_APPLY)?;
    expect_source(ui, &completed)?;
    ui.press("ctrl-s")?;
    ui.expect_file("fixtures/workspace/app/src/main.rs", &completed)?;

    ui.click(&project_node("target:app:bin:app"))?;
    let mark = ui.trace_mark()?;
    choose(ui, "run", "cargo.check")?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_trace(
            mark,
            &[
                ("task.started", "cargo check -p app --bin app"),
                ("task.finished", "Check bin app: succeeded"),
            ],
        )
    })?;
    expect_task(ui, "Check bin app: succeeded")?;
    ui.checkpoint("cargo-checked")
}

/// Seeds an incomplete Rust workspace and locates the implementation.
pub fn prepare_rust_missing_items(ui: &mut Ui<'_>) -> Outcome {
    ui.change_file(
        "fixtures/workspace/app/src/main.rs",
        FileChange::Write(MISSING_SOURCE),
    )?;
    ui.change_file(
        "fixtures/workspace/greeter/src/lib.rs",
        FileChange::Write(include_str!("../../../fixtures/rust-assists/trait.rs")),
    )?;
    ui.double_click(&project_node("target:app:bin:app"))?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.click(LANGUAGE_SERVERS_TAB)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "1", "0")
    })?;
    ui.click("doc.source")?;
    go_to_position(ui, "5:7", "Ln 5, Col 7")
}

fn request_match_action(ui: &mut Ui<'_>) -> Outcome {
    go_to_position(ui, "22:10", "Ln 22, Col 10")?;
    request_code_action(ui, true, is_match_action)
}

/// Prepares the incomplete match for the dropped row click.
pub fn prepare_match_action(ui: &mut Ui<'_>) -> Outcome {
    prepare_rust_missing_items(ui)?;
    go_to_position(ui, "18:10", "Ln 18, Col 10")?;
    request_code_action(ui, true, is_match_action)
}

/// Selects the match assist through its visible row.
pub fn pick_match_action(ui: &mut Ui<'_>) -> Outcome {
    pick_source_choice(ui, is_match_action)
}

fn preview_missing_items(
    ui: &mut Ui<'_>,
    checkpoints: [&str; 3],
    title: &str,
    before: &str,
    after: &str,
) -> Outcome {
    expect_preview_files(ui, &["main.rs"])?;
    expect_source(ui, before)?;
    ui.checkpoint(checkpoints[0])?;
    ui.click(EDIT_APPLY)?;
    ui.expect_text_contains("status.message", &format!("Applied `{title}`"))?;
    ui.expect_focused("doc.source")?;
    expect_source(ui, after)?;
    ui.checkpoint(checkpoints[1])?;
    ui.press("ctrl-z")?;
    expect_source(ui, before)?;
    ui.checkpoint(checkpoints[2])
}

fn expect_source(ui: &mut Ui<'_>, expected: &str) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.expect_text("doc.selection", expected)
}

/// Native scenario that confirms and cancels cross-package language edits.
pub const LANGUAGE_EDIT_PREVIEW: &str = "language-edit-preview";
/// Native workflow exercising all formatting controls through the protocol.
pub const RUST_FORMATTING: &str = "rust-formatting";
/// Native workflow with the installed rust-analyzer and rustfmt.
pub const RUSTFMT_PROJECT_STYLE: &str = "rustfmt-project-style";
/// Negative control that drops Format Document's shortcut.
pub const DROPPED_FORMAT_SHORTCUT: &str = "dropped-keyboard-formatting-rust";

/// Initial text used by the native formatting scenarios.
pub const UNFORMATTED_RUST: &str =
    "use std::io;\nuse std::fmt;\nfn main() {\nlet future=async{1};\nlet _=future;\n}\n";
/// Formatted line expected from the scripted selection and document replies.
pub const FORMATTED_RUST_LINE: &str = "  let future = async { 1 };";

/// Opens the fixture and places the caret on the name the formatter moves.
pub fn prepare_rust_formatting(ui: &mut Ui<'_>) -> Outcome<String> {
    ui.double_click(&project_node("target:app:bin:app"))?;
    ui.expect_text("doc.source", "use std::io;")?;
    let (tab, _) = selected_document(ui, "projects.source")?;
    ui.click(LANGUAGE_SERVERS_TAB)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "1", "0")
    })?;
    ui.click("doc.source")?;
    go_to_position(ui, "4:5", "Ln 4, Col 5")?;
    ui.expect_text("doc.source", "let future=async{1};")?;
    Ok(tab["doc.tab.projects.source:".len()..].to_owned())
}

/// Invokes the shortcut and checks that it reached the format command.
pub fn format_document_by_shortcut(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("alt-shift-f")?;
    ui.expect_trace(mark, &[("ui.activate", "key.alt-shift-f")])?;
    ui.expect_text("doc.source", FORMATTED_RUST_LINE)?;
    ui.expect_text_contains("doc.position", "Ln 4, Col 7")
}

fn rust_formatting(ui: &mut Ui<'_>) -> Outcome {
    let main = prepare_rust_formatting(ui)?;
    ui.click("menu.code")?;
    ui.expect_present("menu.code.format-document")?;
    ui.expect_present("menu.code.format-selection")?;
    ui.expect_present("menu.code.organize-imports")?;
    ui.checkpoint("code-menu")?;
    ui.press("escape")?;
    format_document_by_shortcut(ui)?;
    ui.checkpoint("shortcut-formatted")?;
    ui.press("ctrl-z")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_file(&main, UNFORMATTED_RUST)?;

    go_to_position(ui, "4:5", "Ln 4, Col 5")?;
    choose(ui, "code", "format-document")?;
    ui.expect_text("doc.source", FORMATTED_RUST_LINE)?;
    ui.press("ctrl-z")?;
    ui.expect_text("doc.save-state", "Saved")?;

    go_to_position(ui, "4:1", "Ln 4, Col 1")?;
    ui.press("shift-end")?;
    choose(ui, "code", "format-selection")?;
    ui.expect_text("doc.source", FORMATTED_RUST_LINE)?;
    ui.checkpoint("selection-formatted")?;
    ui.press("ctrl-s")?;
    let selected = UNFORMATTED_RUST.replace("let future=async{1};", FORMATTED_RUST_LINE);
    ui.expect_file(&main, &selected)?;
    ui.expect_text("doc.save-state", "Saved")?;

    choose(ui, "code", "organize-imports")?;
    ui.expect_text_contains("status.message", "Organize imports")?;
    go_to_position(ui, "1:1", "Ln 1, Col 1")?;
    ui.expect_text("doc.source", "use std::fmt;")?;
    ui.checkpoint("imports-organized")?;
    ui.press("ctrl-z")?;
    ui.expect_text("doc.save-state", "Saved")?;

    ui.press("ctrl-alt-p")?;
    let setting = "doc.setting.editor.format-on-save";
    expect_setting(ui, setting, "false (default)")?;
    edit_settings_file(
        ui,
        "doc.open-user",
        "# RetroWork user settings.",
        &["[editor]", "format-on-save = true"],
    )?;
    ui.press("ctrl-alt-p")?;
    expect_setting(ui, setting, "true (user file)")?;
    ui.checkpoint("format-on-save-enabled")?;
    ui.click(&format!("doc.tab.projects.source:{main}"))?;
    go_to_position(ui, "4:1", "Ln 4, Col 1")?;
    ui.press("shift-end")?;
    ui.type_text("let future=async{1};")?;
    ui.press("ctrl-s")?;
    ui.expect_file(
        &main,
        &selected.replace("let _=future;", "  let _ = future;"),
    )?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.checkpoint("formatted-on-save")?;

    ui.change_file(
        "fixtures/workspace/.retrowork-e2e-answers.json",
        FileChange::Replace(
            r#"{"textDocument/formatting":{"error":"rustfmt component is not installed"}}"#,
        ),
    )?;
    go_to_position(ui, "4:1", "Ln 4, Col 1")?;
    ui.press("shift-end")?;
    ui.type_text("let future=async{2};")?;
    ui.press("ctrl-s")?;
    ui.expect_text_contains("status.message", "rustup component add rustfmt")?;
    ui.expect_file(
        &main,
        &selected
            .replace(FORMATTED_RUST_LINE, "let future=async{2};")
            .replace("let _=future;", "  let _ = future;"),
    )?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.checkpoint("missing-rustfmt")
}

fn rustfmt_project_style(ui: &mut Ui<'_>) -> Outcome {
    let main = prepare_rust_formatting(ui)?;
    ui.click("menu.code")?;
    ui.expect_absent("menu.code.organize-imports")?;
    ui.press("escape")?;
    // First analysis may still be loading the Cargo edition when the server is ready.
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.wait_for("rust-analyzer finished loading", |snapshot| {
            snapshot
                .text(ANALYSIS_STATUS)
                .is_some_and(|status| status.contains("ready"))
        })
    })?;
    format_document_by_shortcut(ui)?;
    ui.press("ctrl-s")?;
    let expected = UNFORMATTED_RUST
        .replace("use std::io;\nuse std::fmt;", "use std::fmt;\nuse std::io;")
        .replace("let future=async{1};", FORMATTED_RUST_LINE)
        .replace("let _=future;", "  let _ = future;");
    ui.expect_file(&main, &expected)?;
    ui.checkpoint("rustfmt-project-style")
}
/// Negative control for the diff component's file disclosure.
pub const DROPPED_EDIT_DISCLOSURE: &str = "dropped-pointer-collapsing-language-preview";
/// The Apply button for a checked workspace change.
pub const EDIT_APPLY: &str = "view.language-server.assist.preview.apply";
const EDIT_CANCEL: &str = "view.language-server.assist.preview.cancel";

fn language_edit_preview(ui: &mut Ui<'_>) -> Outcome {
    let main = select_workspace_main(ui)?;
    let workspace = Path::new(&main)
        .ancestors()
        .nth(3)
        .ok_or("no workspace root")?;
    let closed =
        ["greeter/src/lib.rs", "greeter/tests/greeting.rs"].map(|path| workspace.join(path));
    let paths = closed
        .each_ref()
        .map(|path| path.to_str().expect("workspace paths are UTF-8"));
    let originals = [ui.read_file(paths[0])?, ui.read_file(paths[1])?];
    let expect_closed = |ui: &mut Ui<'_>, renamed: bool| -> Outcome {
        for (path, text) in paths.into_iter().zip(&originals) {
            if renamed {
                ui.expect_file(path, &text.replace("greeting(", "salutation("))?;
            } else {
                ui.expect_file(path, text)?;
            }
        }
        Ok(())
    };

    enlarge_edit_preview(ui)?;
    prepare_workspace_rename(ui, true)?;
    ui.expect_text_contains("doc.source", "greeter::greeting")?;
    expect_closed(ui, false)?;
    ui.checkpoint("preview")?;
    set_preview_file_collapsed(ui, true)?;
    ui.checkpoint("file-collapsed")?;
    set_preview_file_collapsed(ui, false)?;
    ui.checkpoint("file-expanded")?;
    let area = ui.visible("dock.bottom")?.bounds;
    ui.scroll_at(area.center(), 12)?;
    expect_preview_files(ui, &["greeter/tests/greeting.rs"])?;
    ui.checkpoint("last-file")?;
    let mark = ui.trace_mark()?;
    ui.click(EDIT_CANCEL)?;
    ui.expect_trace(mark, &[("ui.activate", EDIT_CANCEL)])?;
    ui.expect_text("status.message", "Language edit cancelled")?;
    ui.expect_absent(EDIT_APPLY)?;
    ui.expect_text_contains("doc.source", "greeter::greeting")?;
    expect_closed(ui, false)?;
    ui.checkpoint("cancelled")?;

    prepare_workspace_rename(ui, false)?;
    apply_workspace_rename(ui)?;
    ui.expect_text_contains("doc.source", "greeter::salutation")?;
    expect_closed(ui, true)?;
    ui.checkpoint("applied")?;

    let mark = ui.trace_mark()?;
    choose(ui, "code", "undo-edit")?;
    ui.expect_trace(mark, &[("command.executed", "language-server.undo-edit")])?;
    ui.expect_text_contains("doc.source", "greeter::greeting")?;
    expect_closed(ui, false)?;
    let undone = "Undid the language edit in 3 files";
    ui.expect_text("status.message", undone)?;
    assistance_row(ui, |line| line == undone)?;
    ui.checkpoint("undone")
}

/// Native recovery after stopping a mixed open and closed file edit.
pub const WORKSPACE_EDIT_RECOVERY: &str = "workspace-edit-recovery";
/// Dropped Apply click in the workspace edit recovery scenario.
pub const DROPPED_EDIT_RECOVERY: &str = "dropped-pointer-applying-interrupted-edit";

/// The scripted refactoring offered in the workspace recovery fixture.
pub const RECOVERY_REFACTOR: &str = "Rename greeting throughout the workspace";

/// Opens a checked workspace refactor from the Code Actions shortcut.
pub fn prepare_recovery_refactor(ui: &mut Ui<'_>) -> Outcome {
    prepare_rust_assistance(ui)?;
    let is_refactor = |line: &str| line == RECOVERY_REFACTOR;
    request_code_action(ui, true, is_refactor)?;
    pick_source_choice(ui, is_refactor)?;
    expect_preview_files(ui, &["app/src/main.rs", "greeter/src/lib.rs"])
}

/// Applies the preview and checks that the clicked control reached the application.
pub fn start_workspace_refactor(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(EDIT_APPLY)?;
    ui.expect_trace(mark, &[("ui.activate", EDIT_APPLY)])?;
    ui.expect_text("status.message", "Applying language edit…")
}

/// Native preview of the resource operations in one scripted code action.
pub const LANGUAGE_RESOURCE_PREVIEW: &str = "language-resource-preview";

fn language_resource_preview(ui: &mut Ui<'_>) -> Outcome {
    let main = select_workspace_main(ui)?;
    enlarge_bottom_dock(ui, 205.)?;
    prepare_rust_assistance(ui)?;
    let reorganize = |line: &str| line == "Reorganize source files";
    request_code_action(ui, true, |line| line == "Add comment 1")?;
    ui.wait_for("the resource action below the visible rows", |snapshot| {
        visible_source_choice(snapshot, reorganize).is_none()
    })?;
    let list = ui.visible(SOURCE_CHOICES)?.bounds;
    ui.scroll_at(list.center(), 12)?;
    source_choice_row(ui, reorganize)?;
    ui.checkpoint("resource-action-scrolled")?;
    pick_source_choice(ui, reorganize)?;
    ui.expect_text(EDIT_APPLY, "Apply")?;
    ui.expect_text(EDIT_CANCEL, "Cancel")?;
    for (label, counts) in [
        ("created.rs (Create)", "+1 -0"),
        ("move_me.rs (Rename to app/src/moved.rs)", "+0 -1"),
        ("moved.rs (Rename from app/src/move_me.rs)", "+1 -0"),
        ("retired.rs (Delete)", "+0 -1"),
    ] {
        ui.wait_for(label, |snapshot| {
            snapshot
                .with_prefix("view.language-server.assist.preview.file.")
                .iter()
                .any(|file| file.label == label && file.value.as_deref() == Some(counts))
        })?;
    }
    ui.expect_count("view.language-server.assist.preview.file.", 4)?;
    ui.checkpoint("resource-operations")?;
    let mark = ui.trace_mark()?;
    ui.click(EDIT_CANCEL)?;
    ui.expect_trace(mark, &[("ui.activate", EDIT_CANCEL)])?;
    ui.expect_text("status.message", "Language edit cancelled")?;
    let sources = Path::new(&main).parent().ok_or("main has no parent")?;
    let path = |name| sources.join(name).to_string_lossy().into_owned();
    ui.expect_file(&path("move_me.rs"), "pub fn retained() {}\n")?;
    ui.expect_file(&path("retired.rs"), "pub fn retired() {}\n")
}

/// Gives the multi-file diff room in the dock using its normal divider.
pub fn enlarge_edit_preview(ui: &mut Ui<'_>) -> Outcome {
    enlarge_bottom_dock(ui, 155.)
}

fn enlarge_bottom_dock(ui: &mut Ui<'_>, height: f32) -> Outcome {
    let bottom = ui.visible("dock.bottom")?.bounds;
    let (x, y) = bottom_divider(&bottom);
    ui.drag((x, y), (x, y - height))?;
    ui.expect_extent("dock.bottom", true, bottom.height + height)
        .map(drop)
}

/// Opens a cross-package preview by mouse or keyboard, with the library closed.
pub fn prepare_workspace_rename(ui: &mut Ui<'_>, by_keyboard: bool) -> Outcome {
    prepare_rust_assistance(ui)?;
    request_rename(ui, by_keyboard, "salutation")?;
    expect_preview_files(ui, &["app/src/main.rs", "greeter/src/lib.rs"])
}

fn request_rename(ui: &mut Ui<'_>, by_keyboard: bool, name: &str) -> Outcome {
    let rename = Control::new("f2", "rename", "rename");
    assist_until_then(
        ui,
        &rename,
        by_keyboard,
        |snapshot| snapshot.find(EDIT_APPLY).is_some(),
        |ui| {
            ui.expect_focused(ASSISTANCE_INPUT)?;
            ui.press("ctrl-a")?;
            ui.type_text(name)?;
            ui.press("enter")
        },
    )
}

fn expect_preview_files(ui: &mut Ui<'_>, paths: &[&str]) -> Outcome {
    ui.wait_for(
        &format!("line changes to {}", paths.join(", ")),
        |snapshot| {
            let files = snapshot.with_prefix("view.language-server.assist.preview.file.");
            paths.iter().all(|path| {
                files.iter().any(|file| {
                    file.label.ends_with(path)
                        && file
                            .value
                            .as_deref()
                            .is_some_and(|value| value.starts_with('+') && !value.starts_with("+0"))
                })
            })
        },
    )
    .map(drop)
}

/// Clicks the built-in disclosure beside the first header and checks the
/// neighboring header moves as that file's changed rows disappear or return.
pub fn set_preview_file_collapsed(ui: &mut Ui<'_>, collapsed: bool) -> Outcome {
    const FILE: &str = "app/src/main.rs";
    const NEXT: &str = "view.language-server.assist.preview.file.greeter/src/lib.rs";
    let neighbor = ui.visible(NEXT)?.bounds.y;
    set_preview_disclosure(ui, FILE, collapsed)?;
    ui.wait_for(
        "the adjacent file header to move with the changed rows",
        |snapshot| {
            snapshot.find(NEXT).is_some_and(|node| {
                node.visible.is_some()
                    && if collapsed {
                        node.bounds.y < neighbor - 30.
                    } else {
                        node.bounds.y > neighbor + 30.
                    }
            })
        },
    )
    .map(drop)
}

fn set_preview_disclosure(ui: &mut Ui<'_>, path: &str, collapsed: bool) -> Outcome {
    let id = format!("view.language-server.assist.preview.file.{path}");
    let header = ui.visible(&id)?.bounds;
    let mark = ui.trace_mark()?;
    // The component places its disclosure immediately before the header content.
    ui.click_at(header.x - 15., header.center().1)?;
    let event = if collapsed {
        "diff.file-collapsed"
    } else {
        "diff.file-expanded"
    };
    ui.expect_trace(mark, &[(event, path)])?;
    ui.expect_selected(&id, collapsed)
}

/// Clicks Apply and requires a trace from the actual preview control.
pub fn apply_workspace_rename(ui: &mut Ui<'_>) -> Outcome {
    apply_rename_preview(ui, "Renamed `greeting` in 3 files")
}

fn apply_rename_preview(ui: &mut Ui<'_>, result: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(EDIT_APPLY)?;
    ui.expect_trace(mark, &[("ui.activate", EDIT_APPLY)])?;
    ui.expect_text("status.message", result)?;
    ui.expect_absent(EDIT_APPLY)
}

/// Element id of the Assistance tab in the bottom dock.
pub const ASSISTANCE_TAB: &str = "dock.bottom.tab.language-server.assist";
/// Prefix of the lines of the Assistance view.
const ASSISTANCE_LINE: &str = "view.language-server.assist.node.";
/// Element id of the Assistance view's input field, which takes a new name.
const ASSISTANCE_INPUT: &str = "view.language-server.assist.input";

fn rust_analyzer_assistance(ui: &mut Ui<'_>) -> Outcome {
    open_workspace_main(ui)?;
    prepare_rust_assistance(ui)?;
    request_rust_assistance(ui)
}

/// With the workspace fixture's `app/src/main.rs` open as `main`, waits until
/// rust-analyzer is ready, then uses the Code menu and its shortcuts:
///
/// - shows the documentation and the signature of `greeting`, each from its
///   shortcut and from the menu;
/// - types a local variable, renames it with F2 and a typed name, and takes
///   the rename back with Undo Language Edit;
/// - lists code actions for `main` with Alt+Enter and from the menu, applies
///   one, and undoes it with one Ctrl+Z;
/// - types half a name, sees that nothing is asked or shown, then lists its
///   completions with Ctrl+Space, edits the prefix with the list open, and
///   requests completion from the menu. It inserts a completion by clicking
///   it, types `(` after the inserted name, and undoes both edits.
pub fn assist_rust(ui: &mut Ui<'_>) -> Outcome {
    prepare_rust_assistance(ui)?;
    request_rust_assistance(ui)
}

/// Places the caret on the workspace function whose documentation is requested.
pub fn prepare_rust_assistance(ui: &mut Ui<'_>) -> Outcome {
    ui.click(LANGUAGE_SERVERS_TAB)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "1", "0")
    })?;
    ui.click(ASSISTANCE_TAB)?;
    ui.expect_selected(ASSISTANCE_TAB, true)?;

    // `greeting` in `greeter::greeting("RetroWork")` on line 2.
    let column = 30;
    let mark = ui.trace_mark()?;
    place_cursor(ui, 2, column)?;
    ui.expect_trace_count(mark, "ui.key_down", "right", column - 1)
}

/// Requests documentation from the keyboard, then exercises the remaining assistance controls.
pub fn request_rust_assistance(ui: &mut Ui<'_>) -> Outcome {
    let documented = |snapshot: &UiSnapshot| {
        let lines = assistance(snapshot);
        lines.first() == Some(&"Documentation for `greeting`")
            && (lines.iter()).any(|line| line.contains("pub fn greeting(name: &str) -> String"))
    };
    let documentation = Control::new("ctrl-alt-d", "documentation", "documentation");
    assist_until(ui, &documentation, true, documented)?;
    ui.checkpoint("documentation-shown")?;
    assist_until(ui, &documentation, false, documented)?;

    // Just inside the parentheses.
    place_cursor(ui, 2, 38)?;
    let signed = |snapshot: &UiSnapshot| {
        let lines = assistance(snapshot);
        lines.first() == Some(&"Signature help")
            && (lines.iter()).any(|line| line.starts_with("▶ ") && line.contains("name: &str"))
    };
    let signature = Control::new("ctrl-shift-space", "signature", "signature");
    assist_until(ui, &signature, true, signed)?;
    ui.checkpoint("signature-shown")?;
    assist_until(ui, &signature, false, signed)?;

    // A local variable typed after the opening brace of `main`.
    place_cursor(ui, 1, 12)?;
    ui.press("enter")?;
    ui.type_text("let name = 1;")?;
    ui.press("left")?;
    for _ in 0..4 {
        ui.press("left")?;
    }
    let renamed =
        |snapshot: &UiSnapshot| assistance(snapshot).first() == Some(&"Renamed `name` in 1 file");
    let rename = Control::new("f2", "rename", "rename");
    assist_until_then(ui, &rename, true, renamed, |ui| {
        ui.expect_focused(ASSISTANCE_INPUT)?;
        ui.press("ctrl-a")?;
        ui.type_text("who")?;
        ui.press("enter")
    })?;
    ui.expect_text_contains("doc.source", "let who = 1;")?;
    ui.checkpoint("rename-applied")?;

    let mark = ui.trace_mark()?;
    choose(ui, "code", "undo-edit")?;
    ui.expect_trace(mark, &[("command.executed", "language-server.undo-edit")])?;
    ui.expect_text_contains("doc.source", "let name = 1;")?;
    ui.checkpoint("rename-undone")?;
    // The menu item asks for the name again, and nothing else.
    let mark = ui.trace_mark()?;
    choose(ui, "code", "rename")?;
    ui.expect_trace(mark, &[("command.executed", "language-server.rename")])?;
    ui.expect_focused(ASSISTANCE_INPUT)?;

    // `main` on line 1: rust-analyzer offers to generate documentation.
    place_cursor(ui, 1, 4)?;
    let template = |line: &str| line.starts_with("Generate a documentation template");
    request_code_action(ui, true, template)?;
    for (title, checkpoint) in [
        (
            "Generate a type alias for function with named params",
            "code-actions-listed",
        ),
        (
            "Generate a type alias for function with unnamed params",
            "unnamed-parameters-title",
        ),
    ] {
        let row = source_choice_row(ui, |label| label == title)?;
        let center = ui
            .visible(&row)?
            .visible
            .expect("the row is visible")
            .center();
        ui.scroll_at(center, 0)?;
        let tooltip = format!("source.choices.tooltip.{}", &row[COMPLETION_ROW.len()..]);
        ui.wait_for_up_to(Duration::from_secs(5), title, |snapshot| {
            snapshot
                .find(&tooltip)
                .is_some_and(|node| node.visible == Some(node.bounds) && node.label == title)
        })?;
        ui.checkpoint(checkpoint)?;
    }
    request_code_action(ui, false, template)?;
    pick_source_choice(ui, template)?;
    ui.click(EDIT_APPLY)?;
    ui.expect_text_contains("doc.source", "///")?;
    ui.checkpoint("code-action-applied")?;
    ui.click("doc.source")?;
    ui.press("ctrl-z")?;
    place_cursor(ui, 1, 1)?;
    ui.expect_text("doc.source", "fn main() {")?;

    // Typing asks for nothing and shows nothing.
    ui.click(PROBLEMS_TAB)?;
    ui.expect_selected(ASSISTANCE_TAB, false)?;
    place_cursor(ui, 2, 1)?;
    ui.press("end")?;
    ui.press("enter")?;
    let mark = ui.trace_mark()?;
    ui.type_text("greeter::gre")?;
    ui.expect_text_contains("doc.source", "greeter::gre")?;
    ui.expect_no_trace(mark, "command.executed")?;
    ui.expect_selected(ASSISTANCE_TAB, false)?;
    ui.checkpoint("typing-asks-nothing")?;

    ui.expect_absent(SOURCE_CHOICES)?;
    let complete = Control::new("ctrl-space", "complete", "complete");
    assist_until(ui, &complete, true, greeting_completion)?;
    ui.checkpoint("completions-listed")?;
    ui.type_text("e")?;
    expect_greeting_prefix(ui, "gree")?;
    ui.checkpoint("completion-prefix-extended")?;
    ui.press("backspace")?;
    expect_greeting_prefix(ui, "gre")?;
    ui.checkpoint("completion-prefix-shortened")?;
    ui.press("escape")?;
    ui.expect_absent(SOURCE_CHOICES)?;
    ui.press_repeatedly("left", 3)?;
    ui.press_repeatedly("shift-right", 3)?;
    ui.expect_text("doc.selection", "gre")?;
    assist_until(ui, &complete, true, greeting_completion)?;
    ui.expect_text("doc.selection", "gre")?;
    ui.press("escape")?;
    assist_until(ui, &complete, false, greeting_completion)?;
    ui.expect_text("doc.selection", "gre")?;
    ui.checkpoint("completion-over-selection")?;
    expect_line_without(ui, "greeting")?;
    let row = source_choice_row(ui, |label| label.starts_with("greeting"))?;
    ui.click(&row)?;
    ui.expect_text_contains("doc.source", "greeter::greeting")?;
    ui.checkpoint("completion-applied")?;
    // The cursor is after the inserted name, so typing continues there.
    ui.type_text("(")?;
    ui.expect_text_contains("doc.source", "greeter::greeting(")?;
    expect_line_without(ui, "gre(")?;
    ui.click("doc.source")?;
    ui.press("ctrl-z")?;
    ui.press("ctrl-z")?;
    place_cursor(ui, 3, 1)?;
    ui.press("end")?;
    ui.expect_text_contains("doc.source", "greeter::gre")?;
    expect_line_without(ui, "greeting")
}

/// Waits until the editor and the visible completion results agree on the prefix.
fn expect_greeting_prefix(ui: &mut Ui<'_>, prefix: &str) -> Outcome {
    let line = format!("    greeter::{prefix}");
    let status_suffix = format!(" for `{prefix}`");
    ui.wait_for(
        &format!("the source and completion list for {prefix:?}"),
        |snapshot| {
            snapshot.text("doc.source") == Some(line.as_str())
                && snapshot
                    .text("status.message")
                    .is_some_and(|status| status.ends_with(&status_suffix))
                && greeting_completion(snapshot)
        },
    )
    .map(drop)
}

/// A command of the Code menu with its shortcut.
struct Control {
    shortcut: &'static str,
    /// The menu item, and the end of the command's id.
    item: &'static str,
    command: String,
}

impl Control {
    fn new(shortcut: &'static str, item: &'static str, command: &str) -> Self {
        Self {
            shortcut,
            item,
            command: format!("language-server.{command}"),
        }
    }
}

/// The lines of the Assistance view, the heading first.
fn assistance(snapshot: &UiSnapshot) -> Vec<&str> {
    (snapshot.with_prefix(ASSISTANCE_LINE).into_iter())
        .map(|line| line.label.as_str())
        .collect()
}

/// The element id of the Assistance line that satisfies `wanted`.
fn assistance_row(ui: &mut Ui<'_>, wanted: impl Fn(&str) -> bool) -> Outcome<String> {
    let snapshot = ui.wait_for("a matching Assistance line", |snapshot| {
        snapshot
            .with_prefix(ASSISTANCE_LINE)
            .iter()
            .any(|line| wanted(&line.label))
    })?;
    Ok(snapshot
        .with_prefix(ASSISTANCE_LINE)
        .into_iter()
        .find(|line| wanted(&line.label))
        .expect("the condition found it")
        .id
        .clone())
}

/// Fails if the cursor's line of the active source contains `part`.
fn expect_line_without(ui: &mut Ui<'_>, part: &str) -> Outcome {
    let line = ui.visible("doc.source")?.value.unwrap_or_default();
    if line.contains(part) {
        return Err(format!("`{part}` is in the line {line:?}"));
    }
    Ok(())
}

/// Moves the cursor of the active source to `line` and `column` with the
/// keyboard.
fn place_cursor(ui: &mut Ui<'_>, line: usize, column: usize) -> Outcome {
    const RIGHT_PRESSES_PER_BATCH: usize = 8;

    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    for _ in 1..line {
        ui.press("down")?;
    }
    // GPUI can lay out the workbench between consecutive key events.
    // Observing the caret between batches limits the layout work that can
    // queue ahead of one automation reply.
    let mut remaining = column.saturating_sub(1);
    while remaining > RIGHT_PRESSES_PER_BATCH {
        ui.press_repeatedly("right", RIGHT_PRESSES_PER_BATCH)?;
        remaining -= RIGHT_PRESSES_PER_BATCH;
        let reached = column - remaining;
        ui.expect_text_contains("doc.position", &format!("Ln {line}, Col {reached} ·"))?;
    }
    ui.press_repeatedly("right", remaining)?;
    ui.expect_text_contains("doc.position", &format!("Ln {line}, Col {column} ·"))
}

/// Runs the command of `control` with its shortcut or its menu item until
/// `answered` holds for what the Assistance view shows.
fn assist_until(
    ui: &mut Ui<'_>,
    control: &Control,
    by_keyboard: bool,
    answered: impl Fn(&UiSnapshot) -> bool,
) -> Outcome {
    assist_until_then(ui, control, by_keyboard, answered, |_| Ok(()))
}

/// Like [`assist_until`], with `then` run after each start of the command,
/// such as typing the name a rename asks for. While rust-analyzer loads the
/// workspace its answers fall short, so the command is run again until
/// rust-analyzer has had its full patience.
fn assist_until_then(
    ui: &mut Ui<'_>,
    control: &Control,
    by_keyboard: bool,
    answered: impl Fn(&UiSnapshot) -> bool,
    then: impl Fn(&mut Ui<'_>) -> Outcome,
) -> Outcome {
    let deadline = std::time::Instant::now() + RUST_ANALYZER_PATIENCE;
    loop {
        let mark = ui.trace_mark()?;
        let activation = if by_keyboard {
            ui.press(control.shortcut)?;
            format!("key.{}", control.shortcut)
        } else {
            choose(ui, "code", control.item)?;
            format!("menu.code.{}", control.item)
        };
        ui.expect_trace(mark, &[("ui.activate", &activation)])?;
        if let Some(failure) = ui.command_failure(mark, &control.command)? {
            if !failure.ends_with("rust-analyzer is busy; try again")
                || std::time::Instant::now() >= deadline
            {
                return Err(failure);
            }
            ui.expect_text_contains(ANALYSIS_STATUS, "Analysis ready")?;
            continue;
        }
        ui.expect_trace(mark, &[("command.executed", &control.command)])?;
        then(ui)?;
        let snapshot = ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
            ui.wait_for("an answer from rust-analyzer", |snapshot| {
                let status = snapshot.text("status.message").unwrap_or_default();
                !status.contains("asking about")
                    && !status.contains("enter the new name")
                    && !status.contains("reading the workspace")
            })
        })?;
        if answered(&snapshot) {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err(format!(
                "rust-analyzer did not give the expected answer: {:?}, Assistance {:?}, completion {:?}",
                snapshot.text("status.message"),
                assistance(&snapshot),
                snapshot
                    .with_prefix(COMPLETION_ROW)
                    .iter()
                    .map(|row| &row.label)
                    .collect::<Vec<_>>()
            ));
        }
    }
}

/// Whether the greeter library is the selected document, with the cursor
/// on the name of `greeting`.
fn in_greeter(snapshot: &UiSnapshot) -> bool {
    snapshot
        .with_prefix("doc.tab.projects.source:")
        .iter()
        .any(|tab| tab.selected && tab.id.ends_with("greeter/src/lib.rs"))
        && snapshot
            .text("doc.position")
            .is_some_and(|text| text.contains("Ln 1, Col 8"))
}

fn has_row(snapshot: &UiSnapshot, prefix: &str, wanted: impl Fn(&str) -> bool) -> bool {
    snapshot
        .with_prefix(prefix)
        .iter()
        .any(|row| row.value.as_deref().is_some_and(&wanted))
}

/// Waits for a row whose tab-separated cells satisfy `wanted`, and returns
/// its element id.
fn row_where(ui: &mut Ui<'_>, prefix: &str, wanted: impl Fn(&str) -> bool) -> Outcome<String> {
    let snapshot = ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.wait_for(&format!("a matching `{prefix}` row"), |snapshot| {
            has_row(snapshot, prefix, &wanted)
        })
    })?;
    Ok(snapshot
        .with_prefix(prefix)
        .into_iter()
        .find(|row| row.value.as_deref().is_some_and(&wanted))
        .expect("the condition found it")
        .id
        .clone())
}

/// Asks rust-analyzer with `ask` until `answered` holds. While it is still
/// loading the workspace it may find nothing, find too little or refuse, so
/// each answer that falls short is followed by the question again, until
/// rust-analyzer has had its full patience. A question still waiting, or a
/// rename still waiting for its name, is not an answer.
fn until_answered(
    ui: &mut Ui<'_>,
    ask: impl Fn(&mut Ui<'_>) -> Outcome,
    answered: impl Fn(&UiSnapshot) -> bool,
) -> Outcome {
    let deadline = std::time::Instant::now() + RUST_ANALYZER_PATIENCE;
    loop {
        ask(ui)?;
        let snapshot = ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
            ui.wait_for("an answer from rust-analyzer", |snapshot| {
                answered(snapshot)
                    || snapshot.text("status.message").is_some_and(|status| {
                        !status.contains("asking about")
                            && !status.contains("enter the new name")
                            && !status.contains("reading the workspace")
                    })
            })
        })?;
        if answered(&snapshot) {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            let rows: Vec<&str> = (snapshot.with_prefix(NAVIGATION_ROW).into_iter())
                .filter_map(|row| row.value.as_deref())
                .collect();
            return Err(format!(
                "rust-analyzer did not give the expected answer: {:?}, results {rows:?}",
                snapshot.text("status.message")
            ));
        }
    }
}

/// Element id of the Projects tab in the left dock.
pub const PROJECTS_TAB: &str = "dock.left.tab.projects.tree";
/// Element id of the Files tab in the left dock.
pub const FILES_TAB: &str = "dock.left.tab.projects.files";
const FILES_MENU: &str = "context.tree.projects.files";

/// Element id of a path in the first project's Files tree.
pub fn file_node(path: &str) -> String {
    format!("view.projects.files.node.p1/files/file:{path}")
}

/// Opens Files and discloses the path's directory ancestors as needed.
fn browse_files(ui: &mut Ui<'_>, directory: &str) -> Outcome {
    ui.click(FILES_TAB)?;
    // Files opens the folders of the active source by itself. A click on one
    // of them before that would close it.
    ui.wait_for("Files to show the active source", |snapshot| {
        let selected = |prefix| {
            snapshot
                .with_prefix(prefix)
                .iter()
                .any(|node| node.selected)
        };
        !selected("doc.tab.projects.source:") || selected("view.projects.files.node.")
    })?;
    let ancestors: Vec<_> = Path::new(directory)
        .ancestors()
        .filter(|path| !path.as_os_str().is_empty() && *path != Path::new("."))
        .collect();
    for path in std::iter::once(Path::new(".")).chain(ancestors.into_iter().rev()) {
        let row = file_node(&path.to_string_lossy());
        reveal_project_item(ui, &row)?;
        let snapshot = ui.wait_for("the directory disclosure", |snapshot| {
            snapshot.text(&row).is_some()
        })?;
        if snapshot.text(&row) == Some("collapsed") {
            ui.click(&row)?;
            ui.expect_text(&row, "expanded")?;
        }
    }
    Ok(())
}

/// Element id of the line that shows the state of the current task.
pub const TASK_HEADER: &str = "view.projects.output.header";
/// Element id of the Build Output tab in the bottom dock.
pub const BUILD_OUTPUT_TAB: &str = "dock.bottom.tab.projects.output";
/// Element id of the Problems tab in the bottom dock.
pub const PROBLEMS_TAB: &str = "dock.bottom.tab.projects.problems";

/// How long a step that waits for Cargo may take. Fixtures build from
/// scratch in every scenario.
const CARGO_PATIENCE: Duration = Duration::from_secs(600);

/// Element id of `node` in the first project of the Projects tree.
pub fn project_node(node: &str) -> String {
    format!("view.projects.tree.node.p1/{node}")
}

/// Scrolls the Projects tree until the named row can receive pointer input.
pub fn reveal_project_item(ui: &mut Ui<'_>, id: &str) -> Outcome {
    let dock = ui.visible("dock.left")?.bounds;
    for _ in 0..12 {
        let snapshot = ui.wait_for(id, |snapshot| snapshot.find(id).is_some())?;
        let row = snapshot.find(id).expect("the row was found");
        // The edge of a cut-off row can lie under the divider below the tree.
        if (row.visible).is_some_and(|seen| seen.height >= row.bounds.height - 0.5) {
            return Ok(());
        }
        let below = row.bounds.y + row.bounds.height > dock.y + dock.height;
        ui.scroll_at(dock.center(), if below { 1 } else { -1 })?;
    }
    Err(format!("Could not scroll {id} into view"))
}

/// Chooses `fixtures/<name>` in the system picker and waits for the project tree.
fn type_project(ui: &mut Ui<'_>, name: &str, first_unit: &str) -> Outcome {
    ui.choose_folder(Some(&format!("fixtures/{name}")))?;
    let unit = project_node(&format!("unit:{first_unit}"));
    let snapshot = ui.allowing(CARGO_PATIENCE, |ui| {
        ui.wait_for(&format!("`{unit}` or an open failure"), |snapshot| {
            snapshot.find(&unit).is_some()
                || snapshot
                    .text("view.projects.tree.empty")
                    .is_some_and(|hint| hint.starts_with("Cannot open"))
        })
    })?;
    match snapshot.find(&unit) {
        Some(_) => Ok(()),
        None => Err(snapshot
            .text("view.projects.tree.empty")
            .unwrap_or_default()
            .to_owned()),
    }
}

/// Waits until some visible Build Output line contains `part`.
fn expect_build_line(ui: &mut Ui<'_>, part: &str) -> Outcome {
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.wait_for(
            &format!("a Build Output line containing {part:?}"),
            |snapshot| {
                snapshot
                    .with_prefix(OUTPUT_LINE)
                    .iter()
                    .any(|line| line.label.contains(part))
            },
        )
        .map(drop)
    })
}

/// Prefix of the lines of Build Output.
const OUTPUT_LINE: &str = "view.projects.output.line.";

/// Most wheel turns for a traversal of Build Output.
const MAX_OUTPUT_SCROLLS: usize = 400;

/// With the task stopped, so that Build Output no longer follows new lines,
/// scrolls it back to its first line and then down until a line containing
/// each of `parts` has been seen. A running program's early lines can scroll
/// out of view before a busy host draws the next frame, so they are read
/// once it has stopped.
fn expect_stopped_output(ui: &mut Ui<'_>, parts: &[&str]) -> Outcome {
    let shown = |snapshot: &UiSnapshot| -> Vec<(usize, String)> {
        (snapshot.with_prefix(OUTPUT_LINE).into_iter())
            .filter(|line| line.visible.is_some())
            .filter_map(|line| {
                let index = line.id[OUTPUT_LINE.len()..].parse().ok()?;
                Some((index, line.label.clone()))
            })
            .collect()
    };
    let area = ui.visible("dock.bottom")?;
    let area = area.visible.expect("visible returned it").center();
    let mut snapshot = ui.wait_for("Build Output lines", |snapshot| !shown(snapshot).is_empty())?;
    for _ in 0..MAX_OUTPUT_SCROLLS {
        let first = shown(&snapshot)
            .iter()
            .map(|(index, _)| *index)
            .min()
            .expect("visible output");
        if first == 0 {
            break;
        }
        ui.scroll_at(area, -10)?;
        snapshot = ui.wait_for_up_to(
            Duration::from_secs(5),
            "Build Output to scroll up",
            |snapshot| shown(snapshot).iter().any(|(index, _)| *index < first),
        )?;
    }
    if !shown(&snapshot).iter().any(|(index, _)| *index == 0) {
        return Err("Build Output did not scroll back to its first line".into());
    }

    let mut missing = parts.to_vec();
    for _ in 0..MAX_OUTPUT_SCROLLS {
        let lines = shown(&snapshot);
        missing.retain(|part| !lines.iter().any(|(_, label)| label.contains(part)));
        if missing.is_empty() {
            return Ok(());
        }
        let bottom = lines
            .iter()
            .map(|(index, _)| *index)
            .max()
            .expect("visible output");
        ui.scroll_at(area, 1)?;
        snapshot = ui.wait_for_up_to(
            Duration::from_secs(5),
            &format!("more Build Output while looking for {missing:?}"),
            |snapshot| shown(snapshot).iter().any(|(index, _)| *index > bottom),
        )?;
    }
    Err(format!("Build Output has no line containing {missing:?}"))
}

fn expect_task(ui: &mut Ui<'_>, part: &str) -> Outcome {
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_text_contains(TASK_HEADER, part)
    })
}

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

fn project_open_and_browse(ui: &mut Ui<'_>) -> Outcome {
    ui.click(PROJECTS_TAB)?;
    ui.expect_selected(PROJECTS_TAB, true)?;
    ui.expect_text(
        "view.projects.tree.empty",
        "Use File > Open Folder to start.",
    )?;
    ui.checkpoint("empty")?;

    let mark = ui.trace_mark()?;
    ui.press("ctrl-o")?;
    type_project(ui, "workspace", "app")?;
    ui.expect_text("status.message", "Opened workspace (4 units, Cargo)")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "ctrl-o"),
            ("command.executed", "projects.open"),
            ("project.discovering", "fixtures/workspace"),
            ("project.opened", "workspace"),
        ],
    )?;
    for node in [
        "project",
        "unit:app",
        "unit:checks",
        "unit:greeter",
        "unit:slow",
        "target:app:bin:app",
        "target:greeter:lib:greeter",
        "target:greeter:test:greeting",
        "target:slow:bin:slow",
    ] {
        ui.expect_present(&project_node(node))?;
    }
    ui.expect_text(&project_node("project"), "expanded")?;
    ui.checkpoint("project-open")?;

    // Folders collapse and expand.
    ui.click(&project_node("unit:greeter"))?;
    ui.expect_absent(&project_node("target:greeter:test:greeting"))?;
    ui.expect_selected(&project_node("unit:greeter"), true)?;
    ui.click(&project_node("unit:greeter"))?;
    ui.expect_present(&project_node("target:greeter:test:greeting"))?;

    // Double-clicking a target opens its source.
    ui.double_click(&project_node("target:app:bin:app"))?;
    let (_, title) = selected_document(ui, "projects.source")?;
    if title != "main.rs" {
        return Err(format!("expected main.rs to open, got {title:?}"));
    }
    ui.expect_text_contains("doc.source", "fn main() {")?;
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.press("down")?;
    ui.expect_text_contains("doc.source", "greeter::greeting(\"RetroWork\")")?;
    ui.checkpoint("source-open")
}

/// The file that [`ask_to_replace`] chooses in Save As.
const KEPT_FILE: &str = "fixtures/workspace/app/src/kept.rs";
/// What [`KEPT_FILE`] holds until it is replaced.
const KEPT_TEXT: &str = "// kept\n";
const MAIN_FILE: &str = "fixtures/workspace/app/src/main.rs";
const EDITED_TEXT: &str = "// mine";

/// Chooses [`KEPT_FILE`] in the Save As dialog that is open and waits for the
/// question that names it.
fn choose_kept_file(ui: &mut Ui<'_>) -> Outcome {
    ui.choose_save_path(Some(KEPT_FILE))?;
    ui.expect_text_contains("dialog.overwrite.message", "Replace kept.rs?")?;
    ui.expect_text_contains(
        "dialog.overwrite.message",
        "/app/src/kept.rs already exists",
    )?;
    ui.expect_present("dialog.overwrite.cancel")?;
    ui.expect_present("dialog.overwrite.confirm")
}

/// With a source open, creates `kept.rs` beside it, edits the source and asks
/// Save As, by shortcut, to put it there. Ends with the question open.
pub fn ask_to_replace(ui: &mut Ui<'_>) -> Outcome {
    ui.change_file(KEPT_FILE, FileChange::Write(KEPT_TEXT))?;
    replace_source_text(ui, EDITED_TEXT)?;
    ui.press("ctrl-shift-s")?;
    choose_kept_file(ui)
}

/// From [`ask_to_replace`], agrees with the pointer and checks that `kept.rs`
/// holds the edits.
pub fn agree_to_replace(ui: &mut Ui<'_>) -> Outcome {
    ui.click("dialog.overwrite.confirm")?;
    ui.expect_absent("dialog.overwrite.confirm")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_file(KEPT_FILE, EDITED_TEXT)
}

/// From [`ask_to_replace`], refuses with Escape.
pub fn escape_the_replace_question(ui: &mut Ui<'_>) -> Outcome {
    refuse_to_replace(ui, |ui| ui.press("escape"))
}

/// Answers the open question through `refuse` and checks that it closed as
/// refused, keeping the file, the original and the unsaved document.
fn refuse_to_replace(ui: &mut Ui<'_>, refuse: fn(&mut Ui<'_>) -> Outcome) -> Outcome {
    let original = ui.read_file(MAIN_FILE)?;
    let mark = ui.trace_mark()?;
    refuse(ui)?;
    ui.expect_absent("dialog.overwrite.cancel")?;
    ui.expect_trace(mark, &[("dialog.closed", "overwrite.cancel")])?;
    ui.expect_trace_count(mark, "document.confirmed", "", 0)?;
    ui.expect_text("status.message", "Replace cancelled")?;
    ui.expect_text("doc.source", EDITED_TEXT)?;
    ui.expect_text("doc.save-state", "Modified")?;
    expect_title(ui, "main.rs *")?;
    ui.expect_file(KEPT_FILE, KEPT_TEXT)?;
    ui.expect_file(MAIN_FILE, &original)
}

/// Requires the selected source tab to read `expected`, which ends in `*`
/// while the document has unsaved edits.
fn expect_title(ui: &mut Ui<'_>, expected: &str) -> Outcome {
    let (_, title) = selected_document(ui, "projects.source")?;
    if title != expected {
        return Err(format!("expected the tab {expected:?}, got {title:?}"));
    }
    Ok(())
}

/// Opens File > Save As with the pointer.
fn save_as_by_menu(ui: &mut Ui<'_>) -> Outcome {
    ui.click("menu.file")?;
    ui.click("menu.file.save-as")
}

fn save_as_overwrite(ui: &mut Ui<'_>) -> Outcome {
    open_workspace_main(ui)?;
    let original = ui.read_file(MAIN_FILE)?;
    ask_to_replace(ui)?;
    ui.checkpoint("replace-asked")?;

    escape_the_replace_question(ui)?;
    ui.press("ctrl-shift-s")?;
    choose_kept_file(ui)?;
    refuse_to_replace(ui, |ui| ui.press("enter"))?;
    save_as_by_menu(ui)?;
    choose_kept_file(ui)?;
    refuse_to_replace(ui, |ui| ui.click("dialog.overwrite.cancel"))?;
    ui.checkpoint("replace-refused")?;

    // Agreeing writes the file and moves the same document to it.
    save_as_by_menu(ui)?;
    choose_kept_file(ui)?;
    agree_to_replace(ui)?;
    expect_title(ui, "kept.rs")?;
    ui.expect_file(MAIN_FILE, &original)?;
    ui.checkpoint("replaced")?;
    ui.click("doc.source")?;
    ui.press("ctrl-z")?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.press("ctrl-y")?;
    ui.expect_text("doc.source", EDITED_TEXT)?;
    ui.press("end")?;
    ui.type_text(" again")?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_file(KEPT_FILE, "// mine again")?;

    // Another program writes the target while the question is open.
    const CHANGING_FILE: &str = "fixtures/workspace/app/src/changing.rs";
    ui.change_file(CHANGING_FILE, FileChange::Write("// theirs\n"))?;
    ui.press("end")?;
    ui.type_text("!")?;
    ui.press("ctrl-shift-s")?;
    ui.choose_save_path(Some(CHANGING_FILE))?;
    ui.expect_text_contains("dialog.overwrite.message", "Replace changing.rs?")?;
    ui.change_file(CHANGING_FILE, FileChange::Write("// changed meanwhile\n"))?;
    ui.click("dialog.overwrite.confirm")?;
    ui.expect_absent("dialog.overwrite.confirm")?;
    ui.expect_text_contains("status.message", "nothing was overwritten")?;
    ui.expect_file(CHANGING_FILE, "// changed meanwhile\n")?;
    ui.expect_file(KEPT_FILE, "// mine again")?;
    ui.expect_text("doc.source", "// mine again!")?;
    expect_title(ui, "kept.rs *")?;
    ui.checkpoint("changed-target-kept")?;

    // A file open in another document is refused without a question.
    let (kept_tab, _) = selected_document(ui, "projects.source")?;
    ui.double_click(&project_node("target:app:bin:app"))?;
    ui.expect_text_contains("doc.source", "fn main() {")?;
    ui.click(&kept_tab)?;
    ui.expect_text("doc.source", "// mine again!")?;
    let mark = ui.trace_mark()?;
    save_as_by_menu(ui)?;
    ui.choose_save_path(Some(MAIN_FILE))?;
    let refused = "Cannot save as main.rs: it is open in another document";
    ui.expect_text("status.message", refused)?;
    ui.expect_text_contains("doc.position", &format!("{refused} · Ln "))?;
    ui.expect_tooltip(
        "doc.position",
        "/app/src/main.rs: it is open in another document",
    )?;
    ui.expect_absent("dialog.overwrite.confirm")?;
    ui.expect_trace_count(mark, "dialog.opened", "overwrite", 0)?;
    ui.expect_file(MAIN_FILE, &original)?;
    expect_title(ui, "kept.rs *")?;
    ui.checkpoint("open-target-refused")
}

/// Edits a real file through the editor and reopens it to verify the saved contents.
fn source_edit_save_and_close(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_present(PROJECTS_TAB)?;
    ui.press("ctrl-o")?;
    type_project(ui, "workspace", "app")?;
    ui.double_click(&project_node("target:app:bin:app"))?;
    ui.expect_text_contains("doc.source", "fn main() {")?;
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text("x")?;
    ui.expect_text("doc.source", "x")?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.press("ctrl-w")?;
    ui.expect_present("doc.source")?;
    ui.expect_text_contains("status.message", "Unsaved changes")?;
    ui.expect_present("dialog.discard.cancel")?;
    ui.press("escape")?;
    ui.expect_absent("dialog.discard.cancel")?;
    let (tab, _) = selected_document(ui, "projects.source")?;
    ui.click(&format!("{tab}.close"))?;
    ui.expect_present("doc.source")?;
    ui.click("dialog.discard.cancel")?;
    ui.expect_absent("dialog.discard.cancel")?;
    ui.press("ctrl-q")?;
    ui.expect_present("doc.source")?;
    ui.expect_text_contains("status.message", "Unsaved changes")?;
    ui.checkpoint("dirty-close-blocked")?;
    ui.click("dialog.discard.cancel")?;
    ui.expect_absent("dialog.discard.cancel")?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.click("doc.source")?;
    ui.press("ctrl-z")?;
    ui.press("ctrl-home")?;
    ui.expect_text_contains("doc.source", "fn main() {")?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.press("ctrl-y")?;
    ui.expect_text("doc.source", "x")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.press("end")?;
    ui.type_text(" again")?;
    ui.click("menu.file")?;
    ui.click("menu.file.save")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.checkpoint("saved-with-undo-history")?;
    ui.press("ctrl-w")?;
    ui.expect_absent("doc.source")?;
    ui.double_click(&project_node("target:app:bin:app"))?;
    ui.expect_text("doc.source", "x again")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.checkpoint("reopened-from-disk")?;
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text("discard this")?;
    ui.press("ctrl-w")?;
    ui.expect_present("dialog.discard.confirm")?;
    ui.checkpoint("discard-confirmation")?;
    ui.click("dialog.discard.confirm")?;
    ui.expect_absent("doc.source")?;
    ui.expect_absent("dialog.discard.confirm")?;
    ui.double_click(&project_node("target:app:bin:app"))?;
    ui.expect_text("doc.source", "x again")?;
    ui.checkpoint("discard-kept-disk-contents")?;
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text("saved elsewhere")?;
    ui.press("ctrl-shift-s")?;
    ui.choose_save_path(None)?;
    ui.expect_text("doc.source", "saved elsewhere")?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.click("menu.file")?;
    ui.click("menu.file.save-as")?;
    ui.choose_save_path(Some("fixtures/workspace/app/src/renamed.rs"))?;
    ui.expect_text("doc.save-state", "Saved")?;
    let (_, title) = selected_document(ui, "projects.source")?;
    if title != "renamed.rs" {
        return Err(format!("Save As did not update the tab: {title}"));
    }
    ui.click("doc.source")?;
    ui.press("ctrl-z")?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.press("ctrl-y")?;
    ui.expect_text("doc.source", "saved elsewhere")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.press("end")?;
    ui.type_text("!")?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.checkpoint("saved-as-new-file")?;
    ui.press("ctrl-w")?;
    ui.expect_absent("doc.source")?;
    ui.double_click(&project_node("target:app:bin:app"))?;
    ui.expect_text("doc.source", "x again")?;
    ui.checkpoint("save-as-left-original-unchanged")?;
    let (first_tab, _) = selected_document(ui, "projects.source")?;
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text("first saved together")?;
    ui.double_click(&project_node("target:greeter:lib:greeter"))?;
    ui.expect_text_contains("doc.source", "greeting")?;
    let (second_tab, _) = selected_document(ui, "projects.source")?;
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text("second saved together")?;
    ui.press("ctrl-alt-s")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_selected(&second_tab, true)?;
    ui.click(&first_tab)?;
    ui.expect_text("doc.source", "first saved together")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.press("ctrl-w")?;
    ui.click(&second_tab)?;
    ui.press("ctrl-w")?;
    ui.double_click(&project_node("target:app:bin:app"))?;
    ui.expect_text("doc.source", "first saved together")?;
    ui.double_click(&project_node("target:greeter:lib:greeter"))?;
    ui.expect_text("doc.source", "second saved together")?;
    ui.click("doc.source")?;
    ui.press("end")?;
    ui.type_text("!")?;
    ui.click("menu.file")?;
    ui.click("menu.file.save-all")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.checkpoint("save-all-preserved-both-files")?;
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text("discard on reload")?;
    ui.click("menu.file")?;
    ui.click("menu.file.reload")?;
    ui.click("dialog.discard.cancel")?;
    // A closing dialog keeps its controls until it has gone; wait before opening another.
    ui.expect_absent("dialog.discard.cancel")?;
    ui.expect_text("doc.source", "discard on reload")?;
    ui.click("menu.file")?;
    ui.click("menu.file.reload")?;
    ui.click("dialog.discard.confirm")?;
    ui.expect_text("doc.source", "second saved together!")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_text_contains("status.message", "Reloaded")?;
    ui.click("doc.source")?;
    ui.press("ctrl-z")?;
    ui.expect_text("doc.source", "second saved together!")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.checkpoint("reloaded-without-stale-undo")
}

/// The text the find scenario searches: three lines with `red` in seven places.
const FIND_LINES: [&str; 3] = ["red green red", "Red RED redo", "green red_x red"];

/// Replaces the active source's text with `lines`, one per line.
fn type_lines(ui: &mut Ui<'_>, lines: &[&str]) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            ui.press("enter")?;
        }
        ui.type_text(line)?;
    }
    ui.expect_text("doc.save-state", "Modified")
}

/// Saves a known source and opens Find from the Edit menu.
fn open_find_with_sample_text(ui: &mut Ui<'_>) -> Outcome {
    type_lines(ui, &FIND_LINES)?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;

    ui.click("menu.edit")?;
    ui.click("menu.edit.find")?;
    ui.expect_focused("doc.find.query")?;
    ui.expect_absent("doc.find.replacement")
}

/// Types the query and checks that the first of seven matches is current.
fn find_red(ui: &mut Ui<'_>) -> Outcome {
    ui.type_text("red")?;
    ui.expect_text("doc.find.count", "1/7")
}

/// Establishes pointer focus before preparing the first match for a navigation fault.
pub fn prepare_find_matches(ui: &mut Ui<'_>) -> Outcome {
    open_find_with_sample_text(ui)?;
    ui.click("doc.find.query")?;
    find_red(ui)
}

/// With the find bar showing seven matches of `red` and the first current,
/// steps through them with Enter, Shift+Enter and the buttons.
pub fn step_through_matches(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_text("doc.selection", "red")?;
    ui.press("enter")?;
    ui.expect_text("doc.find.count", "2/7")?;
    ui.press("shift-enter")?;
    ui.expect_text("doc.find.count", "1/7")?;
    ui.click("doc.find.next")?;
    ui.expect_text("doc.find.count", "2/7")?;
    ui.click("doc.find.previous")?;
    ui.expect_text("doc.find.count", "1/7")
}

/// Replaces the text of the find field, which must have the keyboard.
fn type_query(ui: &mut Ui<'_>, query: &str) -> Outcome {
    ui.press("ctrl-a")?;
    ui.type_text(query)
}

/// Moves the cursor with Ctrl+G and checks the status line names `place`.
fn go_to(ui: &mut Ui<'_>, typed: &str, place: &str, line: &str) -> Outcome {
    go_to_position(ui, typed, place)?;
    ui.expect_text("doc.source", line)
}

fn go_to_position(ui: &mut Ui<'_>, typed: &str, place: &str) -> Outcome {
    ui.press("ctrl-g")?;
    ui.expect_focused("doc.goto.line")?;
    type_query(ui, typed)?;
    ui.press("enter")?;
    ui.expect_absent("doc.goto.line")?;
    ui.expect_text_contains("doc.position", place)
}

fn find_replace_and_go_to_line(ui: &mut Ui<'_>) -> Outcome {
    open_workspace_main(ui)?;
    find_and_replace_in_active_source(ui)
}

/// Runs the find, replace and go-to-line workflow in the active editable
/// source, whose text it replaces and saves.
pub fn find_and_replace_in_active_source(ui: &mut Ui<'_>) -> Outcome {
    open_find_with_sample_text(ui)?;
    find_red(ui)?;
    step_through_matches(ui)?;
    ui.checkpoint("found-text")?;
    ui.press("escape")?;
    ui.expect_absent("doc.find.query")?;
    ui.expect_focused("doc.source")?;
    ui.press("ctrl-f")?;
    ui.expect_focused("doc.find.query")?;
    ui.expect_text("doc.find.query", "red")?;

    // Case, whole word and regular expression change what matches.
    ui.click("doc.find.case")?;
    ui.expect_selected("doc.find.case", true)?;
    ui.expect_text("doc.find.count", "1/5")?;
    ui.click("doc.find.word")?;
    ui.expect_selected("doc.find.word", true)?;
    ui.expect_text("doc.find.count", "1/3")?;
    ui.click("doc.find.next")?;
    ui.expect_text("doc.find.count", "2/3")?;
    ui.expect_text("doc.selection", "red")?;
    ui.click("doc.find.word")?;
    ui.click("doc.find.regex")?;
    ui.expect_selected("doc.find.regex", true)?;
    ui.click("doc.find.query")?;
    type_query(ui, "gr(e+)n")?;
    ui.expect_text("doc.find.count", "1/2")?;
    ui.expect_text("doc.selection", "green")?;
    ui.checkpoint("regular-expression-found")?;
    type_query(ui, "(open")?;
    ui.expect_text_contains("doc.find.message", "Invalid regular expression")?;
    ui.expect_text("doc.find.count", "0/0")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.checkpoint("invalid-expression-reported")?;

    // Edit > Replace and Replace All edit the document.
    ui.press("escape")?;
    ui.click("menu.edit")?;
    ui.click("menu.edit.replace")?;
    ui.expect_present("doc.find.replacement")?;
    ui.click("doc.find.regex")?;
    ui.click("doc.find.case")?;
    ui.click("doc.find.query")?;
    type_query(ui, "red")?;
    ui.expect_text("doc.find.count", "1/7")?;
    ui.click("doc.find.replacement")?;
    ui.type_text("X")?;
    ui.click("doc.find.replace")?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.expect_text("doc.find.message", "Replaced 1 match")?;
    ui.expect_text_contains("doc.find.count", "/6")?;
    ui.click("doc.find.replace-all")?;
    ui.expect_text("doc.find.message", "Replaced 6 matches")?;
    ui.expect_text("doc.find.count", "0/0")?;
    ui.checkpoint("replaced-all")?;
    go_to(ui, "1:1", "Ln 1, Col 1", "X green X")?;
    go_to(ui, "2", "Ln 2, Col 1", "X X Xo")?;
    go_to(ui, "3:3", "Ln 3, Col 3", "green X_x X")?;
    ui.expect_text("doc.save-state", "Modified")?;

    // Replace All is one undo step, and Replace another.
    ui.press("ctrl-z")?;
    go_to(ui, "3", "Ln 3, Col 1", "green red_x red")?;
    go_to(ui, "1", "Ln 1, Col 1", "X green red")?;
    ui.press("ctrl-z")?;
    go_to(ui, "1", "Ln 1, Col 1", "red green red")?;
    ui.expect_text("doc.save-state", "Saved")?;

    // Edit > Go to Line refuses places outside the document.
    ui.click("menu.edit")?;
    ui.click("menu.edit.go-to-line")?;
    ui.expect_focused("doc.goto.line")?;
    ui.type_text("99")?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.goto.message", "Line 99 is outside the document")?;
    type_query(ui, "2:99")?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.goto.message", "Column 99 is outside line 2")?;
    type_query(ui, "two")?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.goto.message", "Enter a line number")?;
    ui.checkpoint("go-to-line-refused")?;
    ui.click("doc.goto.line")?;
    type_query(ui, "3:7")?;
    ui.click("doc.goto.go")?;
    ui.expect_absent("doc.goto.line")?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 7")?;
    ui.press("ctrl-g")?;
    ui.expect_focused("doc.goto.line")?;
    ui.click("doc.goto.close")?;
    ui.expect_absent("doc.goto.line")?;
    ui.click("doc.source")?;
    ui.press("ctrl-h")?;
    ui.expect_present("doc.find.replacement")?;
    ui.click("doc.find.close")?;
    ui.expect_absent("doc.find.query")
}

/// Element id of the palette's search field.
pub const PALETTE_QUERY: &str = "palette.query";
/// Element id of the palette's count of matching commands.
const PALETTE_COUNT: &str = "palette.count";
/// Element id of View > Command Palette….
const PALETTE_MENU_ITEM: &str = "menu.view.command-palette";

/// Element id of the palette entry `id`.
fn palette_item(id: &str) -> String {
    format!("palette.item.{id}")
}

/// The ids of the palette entries drawn and visible, from the top.
fn palette_rows(snapshot: &UiSnapshot) -> Vec<String> {
    let mut rows: Vec<_> = (snapshot.with_prefix("palette.item.").into_iter())
        .filter(|row| row.visible.is_some())
        .collect();
    rows.sort_by(|a, b| a.bounds.y.total_cmp(&b.bounds.y));
    rows.into_iter().map(|row| row.id.clone()).collect()
}

/// Opens the palette with Ctrl+Shift+P and types `query`.
fn search_palette(ui: &mut Ui<'_>, query: &str) -> Outcome {
    ui.press("ctrl-shift-p")?;
    ui.expect_focused(PALETTE_QUERY)?;
    ui.type_text(query)?;
    ui.expect_text(PALETTE_QUERY, query)
}

/// Waits until the highlighted first match is entry `id`, shown as `path`
/// with the shortcut `chord`, empty for none.
fn expect_first_match(ui: &mut Ui<'_>, id: &str, path: &str, chord: &str) -> Outcome {
    let item = palette_item(id);
    ui.wait_for(
        &format!("{item} highlighted first as {path:?} with {chord:?}"),
        |snapshot| {
            palette_rows(snapshot).first() == Some(&item)
                && snapshot.find(&item).is_some_and(|row| {
                    row.selected && row.label == path && row.value.as_deref() == Some(chord)
                })
        },
    )
    .map(drop)
}

/// Waits until the palette has closed and checks that `part` has the
/// keyboard again.
fn expect_palette_closed(ui: &mut Ui<'_>, part: &str) -> Outcome {
    ui.expect_absent(PALETTE_QUERY)?;
    ui.expect_focused(part)
}

/// Runs the highlighted entry `id` with Enter and checks that it ran
/// `command` and that the editor has the keyboard.
fn enter_in_palette(ui: &mut Ui<'_>, id: &str, command: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("enter")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", &palette_item(id)),
            ("dialog.closed", "palette"),
            ("command.executed", command),
        ],
    )?;
    expect_palette_closed(ui, "doc.source")
}

/// Closes the palette with Escape and checks that nothing ran and `part` has
/// the keyboard.
fn escape_palette(ui: &mut Ui<'_>, part: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("escape")?;
    expect_palette_closed(ui, part)?;
    ui.expect_no_trace(mark, "command.executed")
}

/// Runs the palette workflow in the active editable source, whose text it
/// replaces.
pub fn run_commands_from_the_palette(ui: &mut Ui<'_>) -> Outcome {
    prepare_line_source(ui)?;
    ui.press("ctrl-home")?;
    list_filter_and_run(ui)?;
    close_without_running(ui)?;
    refuse_unavailable_command(ui)?;
    run_on_the_selection(ui)?;
    pick_palette_rows(ui)?;
    focus_requested_by_a_command(ui)?;
    search_without_a_match(ui)
}

/// Opens the palette by shortcut, filters it by a fuzzy query and runs the
/// match with Enter in the editor.
fn list_filter_and_run(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-shift-p")?;
    ui.expect_focused(PALETTE_QUERY)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.ctrl-shift-p"),
            ("dialog.opened", "palette"),
        ],
    )?;
    ui.wait_for("every command listed", |snapshot| {
        (snapshot.text(PALETTE_COUNT))
            .and_then(|text| text.strip_suffix(" commands")?.split_once(" of "))
            .is_some_and(|(shown, total)| shown == total && total != "0")
    })?;
    ui.checkpoint("all-commands")?;
    ui.type_text("tgcm")?;
    expect_first_match(
        ui,
        "editor.toggle-comment",
        "Edit › Toggle Comment",
        "Ctrl+Shift+C",
    )?;
    ui.checkpoint("fuzzy-filtered")?;
    enter_in_palette(ui, "editor.toggle-comment", "editor.toggle-comment")?;
    expect_line(ui, 1, "// alpha")?;
    ui.checkpoint("ran-in-the-editor")
}

/// Escape closes the palette opened by shortcut, by menu and from the find
/// field, and gives the keyboard back each time.
fn close_without_running(ui: &mut Ui<'_>) -> Outcome {
    search_palette(ui, "toggle")?;
    escape_palette(ui, "doc.source")?;
    expect_line(ui, 1, "// alpha")?;

    let mark = ui.trace_mark()?;
    ui.click("menu.view")?;
    ui.click(PALETTE_MENU_ITEM)?;
    ui.expect_focused(PALETTE_QUERY)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", PALETTE_MENU_ITEM),
            ("command.executed", "workbench.command-palette"),
            ("dialog.opened", "palette"),
        ],
    )?;
    ui.checkpoint("opened-by-menu")?;
    // The menu took the keyboard from the editor; it goes back there.
    escape_palette(ui, "doc.source")?;
    ui.press("end")?;
    ui.type_text("!")?;
    ui.expect_text("doc.source", "// alpha!")?;

    ui.press("ctrl-f")?;
    ui.expect_focused("doc.find.query")?;
    search_palette(ui, "dock")?;
    escape_palette(ui, "doc.find.query")?;
    ui.press("escape")?;
    ui.expect_focused("doc.source")?;

    // The shortcut also replaces an open context menu.
    ui.press("shift-f10")?;
    ui.expect_present("context.editor")?;
    search_palette(ui, "dock")?;
    ui.expect_absent("context.editor")?;
    escape_palette(ui, "doc.source")
}

/// Copy without selected text is listed with its reason, and neither Enter
/// nor a click runs it.
fn refuse_unavailable_command(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-home")?;
    search_palette(ui, "copy")?;
    let copy = palette_item("editor.copy");
    expect_first_match(ui, "editor.copy", "Editor context menu › Copy", "")?;
    let reason = ui.visible(&copy)?.disabled_reason;
    if reason.as_deref() != Some("Select the text to cut or copy first") {
        return Err(format!("`{copy}` is disabled with {reason:?}"));
    }
    ui.checkpoint("unavailable-command")?;
    for by_pointer in [false, true] {
        let mark = ui.trace_mark()?;
        if by_pointer {
            ui.click(&copy)?;
        } else {
            ui.press("enter")?;
        }
        ui.expect_trace(mark, &[("palette.refused", &copy)])?;
        ui.expect_no_trace(mark, "command.executed")?;
        ui.expect_focused(PALETTE_QUERY)?;
    }
    ui.expect_text_contains("status.message", "Copy cannot run: Select the text")?;
    escape_palette(ui, "doc.source")?;
    refuse_commands_without_their_tab(ui)
}

/// Checks matching disabled reasons in the menu and palette while a source is active.
fn refuse_commands_without_their_tab(ui: &mut Ui<'_>) -> Outcome {
    const NO_LOG: &str = "no log is open; select one in Sources first";
    const NO_FINDER: &str = "Switch to Find File first";
    for (menu, item, command, query, path, chord, reason) in [
        (
            "filters",
            "clear",
            "logs.filter.clear",
            "clear filter",
            "Filters › Clear Filter",
            "Ctrl+Alt+F",
            NO_LOG,
        ),
        (
            "view",
            "reload-log",
            "logs.reload",
            "reload log",
            "View › Reload Log",
            "F5",
            NO_LOG,
        ),
        (
            "tools",
            "open-selected-file",
            "finder.open",
            "open selected file",
            "Tools › Open Selected File",
            "Ctrl+Enter",
            NO_FINDER,
        ),
        (
            "tools",
            "next-result",
            "finder.next",
            "next result",
            "Tools › Next Result",
            "Alt+Down",
            NO_FINDER,
        ),
    ] {
        let row = format!("menu.{menu}.{item}");
        ui.click(&format!("menu.{menu}"))?;
        expect_disabled_reason(ui, &row, reason)?;
        if command == "finder.next" {
            ui.checkpoint("unavailable-finder-menu")?;
        }
        ui.press("escape")?;
        ui.expect_absent(&row)?;
        ui.click("doc.source")?;
        ui.expect_focused("doc.source")?;
        search_palette(ui, query)?;
        expect_first_match(ui, command, path, chord)?;
        let entry = palette_item(command);
        expect_disabled_reason(ui, &entry, reason)?;
        if command == "logs.filter.clear" {
            ui.checkpoint("log-command-refused")?;
        }
        let mark = ui.trace_mark()?;
        ui.press("enter")?;
        ui.expect_trace(mark, &[("palette.refused", &entry)])?;
        ui.expect_no_trace(mark, "command.executed")?;
        ui.expect_focused(PALETTE_QUERY)?;
        ui.expect_text_contains("status.message", &format!("cannot run: {reason}"))?;
        escape_palette(ui, "doc.source")?;
    }
    Ok(())
}

/// Checks the unavailable Close commands and reopens the palette immediately after Escape.
pub fn close_commands_without_a_target(ui: &mut Ui<'_>) -> Outcome {
    ui.click("menu.file")?;
    expect_disabled_reason(ui, "menu.file.close-document", "No document to close")?;
    expect_disabled_reason(ui, "menu.file.close-project", "no project is open")?;
    ui.checkpoint("unavailable-close-menu")?;
    ui.press("escape")?;
    ui.expect_absent("menu.file.close-document")?;

    search_palette(ui, "close document")?;
    refuse_palette_click(ui, "workbench.close-document", "No document to close")?;
    let mark = ui.trace_mark()?;
    ui.press("escape")?;
    ui.expect_absent(PALETTE_QUERY)?;
    search_palette(ui, "close project")?;
    ui.expect_trace(
        mark,
        &[
            ("dialog.closed", "palette"),
            ("ui.key_down", "ctrl-shift-p"),
            ("ui.activate", "key.ctrl-shift-p"),
            ("dialog.opened", "palette"),
        ],
    )?;
    ui.checkpoint("reopened-by-shortcut")?;
    refuse_palette_click(ui, "projects.close", "no project is open")?;
    ui.press("escape")?;
    ui.expect_absent(PALETTE_QUERY)
}

fn refuse_palette_click(ui: &mut Ui<'_>, command: &str, reason: &str) -> Outcome {
    let entry = palette_item(command);
    expect_disabled_reason(ui, &entry, reason)?;
    let mark = ui.trace_mark()?;
    ui.click(&entry)?;
    ui.expect_trace(mark, &[("palette.refused", &entry)])?;
    ui.expect_no_trace(mark, "command.executed")?;
    ui.expect_focused(PALETTE_QUERY)
}

fn expect_disabled_reason(ui: &mut Ui<'_>, id: &str, reason: &str) -> Outcome {
    let shown = ui.visible(id)?.disabled_reason;
    if shown.as_deref() == Some(reason) {
        Ok(())
    } else {
        Err(format!(
            "`{id}` has disabled reason {shown:?}, expected {reason:?}"
        ))
    }
}

/// Checks commands that need output or a Rust source before a document opens.
pub fn commands_without_output_or_source(ui: &mut Ui<'_>) -> Outcome {
    const MACRO_REASON: &str = "Open a Rust source file to expand a macro";
    ui.click("menu.code")?;
    expect_disabled_reason(ui, "menu.code.expand-macro", MACRO_REASON)?;
    ui.press("escape")?;
    ui.expect_absent("menu.code.expand-macro")?;
    search_palette(ui, "expand macro")?;
    expect_disabled_reason(ui, &palette_item("rust.expand-macro"), MACRO_REASON)?;
    ui.checkpoint("unavailable-macro-palette")?;
    ui.press("escape")?;
    ui.expect_absent(PALETTE_QUERY)?;

    choose(ui, "help", "list-modules")?;
    ui.expect_output_contains("active")?;
    choose(ui, "view", "clear-output")?;
    ui.expect_present("view.output.empty")?;
    ui.click("menu.view")?;
    expect_disabled_reason(ui, "menu.view.clear-output", "Output is already empty")?;
    let mark = ui.trace_mark()?;
    ui.click("menu.view.clear-output")?;
    ui.expect_absent("menu.view.clear-output")?;
    ui.expect_no_trace(mark, "command.executed")?;
    ui.expect_present("view.output.empty")?;
    search_palette(ui, "clear output")?;
    expect_disabled_reason(ui, &palette_item("output.clear"), "Output is already empty")?;
    ui.checkpoint("empty-output-palette")?;
    ui.press("escape")?;
    ui.expect_absent(PALETTE_QUERY)?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-l")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.ctrl-l"),
            ("command.failed", "Output is already empty"),
        ],
    )?;
    ui.expect_no_trace(mark, "command.executed")?;
    ui.expect_text_contains("status.message", "Output is already empty")?;
    ui.checkpoint("empty-output-shortcut")
}

/// Copy and Paste act on the selection and cursor the editor had before the
/// palette opened.
fn run_on_the_selection(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-home")?;
    ui.press("shift-end")?;
    ui.expect_text("doc.selection", "// alpha!")?;
    search_palette(ui, "copy")?;
    expect_first_match(ui, "editor.copy", "Editor context menu › Copy", "")?;
    enter_in_palette(ui, "editor.copy", "editor.copy")?;
    ui.expect_text("doc.selection", "// alpha!")?;
    ui.press("ctrl-home")?;
    ui.press("down")?;
    expect_line(ui, 2, "beta")?;
    search_palette(ui, "paste")?;
    enter_in_palette(ui, "editor.paste", "editor.paste")?;
    expect_line(ui, 2, "// alpha!beta")?;
    ui.checkpoint("pasted-at-the-cursor")
}

/// Moves the highlight with the arrow keys, runs a row by pointer, and runs
/// a command that is not about the editor.
pub fn pick_palette_rows(ui: &mut Ui<'_>) -> Outcome {
    search_palette(ui, "line")?;
    let rows = palette_rows(&ui.wait_for("several matches of line", |snapshot| {
        let rows = palette_rows(snapshot);
        rows.len() > 2 && snapshot.find(&rows[0]).is_some_and(|row| row.selected)
    })?);
    ui.press("down")?;
    ui.expect_selected(&rows[1], true)?;
    ui.expect_selected(&rows[0], false)?;
    ui.press("up")?;
    ui.expect_selected(&rows[0], true)?;
    let duplicate = palette_item("editor.duplicate-line");
    let mark = ui.trace_mark()?;
    ui.click(&duplicate)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", &duplicate),
            ("command.executed", "editor.duplicate-line"),
        ],
    )?;
    expect_palette_closed(ui, "doc.source")?;
    ui.press("ctrl-end")?;
    ui.press("ctrl-home")?;
    ui.press("ctrl-a")?;
    ui.expect_text_contains("doc.selection", "beta\n")?;
    let lines = ui.visible("doc.selection")?.value.unwrap_or_default();
    if lines.lines().count() != 5 {
        return Err(format!("`doc.selection` has no duplicated line: {lines:?}"));
    }
    ui.press("ctrl-home")?;

    search_palette(ui, "bottom dock")?;
    expect_first_match(
        ui,
        "view.toggle-bottom-dock",
        "View › Bottom Dock",
        "Ctrl+J",
    )?;
    enter_in_palette(ui, "view.toggle-bottom-dock", "view.toggle-bottom-dock")?;
    ui.expect_absent("dock.bottom")?;
    search_palette(ui, "bottom dock")?;
    ui.click(&palette_item("view.toggle-bottom-dock"))?;
    ui.expect_present("dock.bottom")?;
    expect_palette_closed(ui, "doc.source")
}

/// Go to Line run from the palette opens its bar, which keeps the keyboard.
fn focus_requested_by_a_command(ui: &mut Ui<'_>) -> Outcome {
    search_palette(ui, "go to line")?;
    expect_first_match(ui, "editor.go-to-line", "Edit › Go to Line", "Ctrl+G")?;
    ui.press("enter")?;
    expect_palette_closed(ui, "doc.goto.line")?;
    ui.checkpoint("command-took-the-focus")?;
    ui.press("escape")?;
    ui.expect_focused("doc.source")
}

/// A query typed after a click in the search field that matches nothing
/// says so; a click outside the palette closes it.
fn search_without_a_match(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-shift-p")?;
    ui.expect_focused(PALETTE_QUERY)?;
    ui.click(PALETTE_QUERY)?;
    ui.type_text("qqqq")?;
    ui.expect_present("palette.empty")?;
    ui.expect_text_contains(PALETTE_COUNT, "0 of ")?;
    let mark = ui.trace_mark()?;
    ui.press("enter")?;
    ui.expect_focused(PALETTE_QUERY)?;
    ui.expect_no_trace(mark, "command.executed")?;
    ui.checkpoint("no-match")?;
    let (_, height) = ui.window_size()?;
    let mark = ui.trace_mark()?;
    ui.click_at(20., height - 40.)?;
    expect_palette_closed(ui, "doc.source")?;
    ui.expect_trace(mark, &[("dialog.closed", "palette")])?;
    ui.expect_no_trace(mark, "command.executed")
}

fn command_palette(ui: &mut Ui<'_>) -> Outcome {
    close_commands_without_a_target(ui)?;
    commands_without_output_or_source(ui)?;
    open_workspace_main(ui)?;
    close_running_project_reason(ui)?;
    select_workspace_main(ui)?;
    run_commands_from_the_palette(ui)?;
    top_components_availability(ui)
}

/// Checks the process command on a source tab and then on a log tab.
pub fn top_components_availability(ui: &mut Ui<'_>) -> Outcome {
    const COMMAND: &str = "sample.top-components.run";
    const REASON: &str = "Open a log to show its top components";
    const ROW: &str = "menu.tools.top-components";
    ui.click("menu.tools")?;
    expect_disabled_reason(ui, ROW, REASON)?;
    ui.press("escape")?;
    ui.expect_absent(ROW)?;
    search_palette(ui, "top components")?;
    let entry = palette_item(COMMAND);
    expect_disabled_reason(ui, &entry, REASON)?;
    ui.checkpoint("unavailable-process-command")?;
    let mark = ui.trace_mark()?;
    ui.click(&entry)?;
    ui.expect_trace(mark, &[("palette.refused", &entry)])?;
    ui.expect_no_trace(mark, "plugin.invoked")?;
    ui.press("escape")?;
    ui.expect_absent(PALETTE_QUERY)?;
    ui.click("dock.left.tab.logs.sources")?;
    open_auth(ui)?;
    ui.click("menu.tools")?;
    expect_enabled(ui, ROW)?;
    ui.press("escape")?;
    ui.expect_absent(ROW)?;
    search_palette(ui, "top components")?;
    expect_enabled(ui, &palette_item(COMMAND))?;
    ui.press("escape")?;
    ui.expect_absent(PALETTE_QUERY)
}

fn expect_enabled(ui: &mut Ui<'_>, id: &str) -> Outcome {
    if let Some(reason) = ui.visible(id)?.disabled_reason {
        return Err(format!("`{id}` is disabled because {reason}"));
    }
    Ok(())
}

/// The text the line commands start from.
const LINE_TEXT: [&str; 4] = ["alpha", "beta", "gamma", "delta"];

/// Replaces the active source's text with four short lines.
pub fn prepare_line_source(ui: &mut Ui<'_>) -> Outcome {
    type_lines(ui, &LINE_TEXT)
}

fn source_gutter_marks(ui: &mut Ui<'_>) -> Outcome {
    select_workspace_main(ui)?;
    prepare_gutter_marks(ui)?;
    exercise_gutter_marks(ui)?;
    restore_gutter_mark_with_pastes(ui)
}

/// Pastes back a deleted block one line at a time using the editor clipboard.
fn restore_gutter_mark_with_pastes(ui: &mut Ui<'_>) -> Outcome {
    let first_column = |ui: &mut Ui<'_>, line| -> Outcome {
        ui.press("ctrl-home")?;
        for _ in 1..line {
            ui.press("down")?;
        }
        ui.press("home")
    };
    type_lines(
        ui,
        &["alpha", "beta", "gamma", "delta", "beta", "gamma", "tail"],
    )?;
    ui.click("doc.gutter.3")?;
    ui.expect_selected("doc.gutter.3", true)?;
    first_column(ui, 2)?;
    ui.press("shift-down")?;
    ui.press("shift-down")?;
    ui.expect_text("doc.selection", "beta\ngamma\n")?;
    ui.press("delete")?;
    expect_document(ui, "alpha\ndelta\nbeta\ngamma\ntail")?;
    ui.expect_selected("doc.gutter.2", false)?;
    ui.expect_selected("doc.gutter.4", false)?;

    for (copy_line, paste_line) in [(3, 2), (5, 3)] {
        first_column(ui, copy_line)?;
        ui.press("shift-down")?;
        ui.press("ctrl-c")?;
        first_column(ui, paste_line)?;
        ui.press("ctrl-v")?;
        ui.expect_selected("doc.gutter.3", paste_line == 3)?;
    }
    expect_document(ui, "alpha\nbeta\ngamma\ndelta\nbeta\ngamma\ntail")?;
    ui.expect_selected("doc.gutter.6", false)?;
    ui.checkpoint("restored-after-separate-pastes")
}

/// Sets up a known buffer through real input before the gutter is exercised.
pub fn prepare_gutter_marks(ui: &mut Ui<'_>) -> Outcome {
    prepare_line_source(ui)?;
    expect_document(ui, &LINE_TEXT.join("\n"))?;
    ui.expect_selected("doc.gutter.2", false)
}

/// Clicks the second line's mark strip and waits for the routed event.
pub fn toggle_gutter_mark(ui: &mut Ui<'_>, selected: bool) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click("doc.gutter.2")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("gutter.clicked", "line 2 revision "),
        ],
    )?;
    ui.expect_selected("doc.gutter.2", selected)
}

/// Runs the same gutter input and keyboard workflow in both kinds of window.
pub fn exercise_gutter_marks(ui: &mut Ui<'_>) -> Outcome {
    toggle_gutter_mark(ui, true)?;
    ui.expect_text_contains("doc.gutter.2", "sample.gutter · bookmark · Bookmark")?;
    ui.expect_focused("doc.source")?;
    expect_line(ui, 1, "alpha")?;
    ui.checkpoint("marked")?;

    ui.press("enter")?;
    ui.expect_selected("doc.gutter.2", false)?;
    ui.expect_selected("doc.gutter.3", true)?;
    ui.checkpoint("moved-after-edit")?;

    ui.press("ctrl-z")?;
    ui.expect_selected("doc.gutter.2", true)?;
    ui.expect_selected("doc.gutter.3", false)?;
    expect_document(ui, &LINE_TEXT.join("\n"))?;
    toggle_gutter_mark(ui, false)?;
    expect_document(ui, &LINE_TEXT.join("\n"))?;
    ui.checkpoint("cleared-after-undo")
}

/// Chooses an item of the Edit menu with the pointer.
fn choose_edit(ui: &mut Ui<'_>, item: &str) -> Outcome {
    ui.click("menu.edit")?;
    ui.click(&format!("menu.edit.{item}"))?;
    ui.expect_absent(&format!("menu.edit.{item}"))?;
    ui.expect_focused("doc.source")
}

/// Selects everything to read the source's text, then returns to its start.
pub fn expect_document(ui: &mut Ui<'_>, text: &str) -> Outcome {
    ui.press("ctrl-a")?;
    ui.expect_text("doc.selection", text)?;
    ui.press("ctrl-home")
}

fn expect_active_source(ui: &mut Ui<'_>, path: &str) -> Outcome {
    ui.wait_for(&format!("the focused editor for {path}"), |frame| {
        frame
            .with_prefix("doc.tab.projects.source:")
            .iter()
            .any(|tab| tab.selected && tab.id.ends_with(path))
            && frame
                .find("doc.source")
                .is_some_and(|editor| editor.focused)
    })?;
    Ok(())
}

/// With the editor on the cursor line, checks that line and its number.
fn expect_line(ui: &mut Ui<'_>, number: usize, text: &str) -> Outcome {
    ui.expect_text("doc.source", text)?;
    ui.expect_text_contains("doc.position", &format!("Ln {number}, "))
}

/// Indent, Outdent and Toggle Comment on the second line of the four lines,
/// by menu and by shortcut.
pub fn indent_and_comment_lines(ui: &mut Ui<'_>) -> Outcome {
    expect_document(ui, &LINE_TEXT.join("\n"))?;
    ui.press("down")?;
    choose_edit(ui, "indent")?;
    expect_line(ui, 2, "    beta")?;
    ui.press("ctrl-shift-c")?;
    expect_line(ui, 2, "    // beta")?;
    choose_edit(ui, "toggle-comment")?;
    expect_line(ui, 2, "    beta")?;
    ui.press("ctrl-shift-c")?;
    expect_line(ui, 2, "    // beta")?;
    ui.press("alt-shift-left")?;
    expect_line(ui, 2, "// beta")?;
    ui.press("alt-shift-right")?;
    expect_line(ui, 2, "    // beta")?;
    choose_edit(ui, "outdent")?;
    expect_line(ui, 2, "// beta")?;
    ui.checkpoint("indented-and-commented")
}

/// Move Line Down and Up by shortcut and menu, from the commented second line
/// to the bottom and back, which the last line refuses.
pub fn move_lines(ui: &mut Ui<'_>) -> Outcome {
    ui.press("alt-shift-down")?;
    expect_line(ui, 3, "// beta")?;
    choose_edit(ui, "move-line-down")?;
    expect_line(ui, 4, "// beta")?;
    ui.press("alt-shift-down")?;
    ui.expect_text_contains("status.message", "Already at the last line")?;
    expect_line(ui, 4, "// beta")?;
    ui.press("alt-shift-up")?;
    expect_line(ui, 3, "// beta")?;
    choose_edit(ui, "move-line-up")?;
    expect_line(ui, 2, "// beta")?;
    expect_document(ui, "alpha\n// beta\ngamma\ndelta")?;
    ui.checkpoint("lines-moved")
}

/// Toggle Comment on three selected lines, which one undo reverts.
pub fn comment_selected_lines(ui: &mut Ui<'_>) -> Outcome {
    for _ in 0..3 {
        ui.press("shift-down")?;
    }
    ui.press("ctrl-shift-c")?;
    ui.expect_text("doc.selection", "// alpha\n// // beta\n// gamma\n")?;
    ui.press("ctrl-z")?;
    expect_document(ui, "alpha\n// beta\ngamma\ndelta")
}

/// Duplicate Line by shortcut and menu, then Delete Line on one line and on a
/// selection of two, which one undo restores.
pub fn duplicate_and_delete_lines(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-shift-down")?;
    expect_line(ui, 2, "alpha")?;
    ui.press("down")?;
    choose_edit(ui, "duplicate-line")?;
    expect_line(ui, 4, "// beta")?;
    expect_document(ui, "alpha\nalpha\n// beta\n// beta\ngamma\ndelta")?;
    for _ in 0..3 {
        ui.press("down")?;
    }
    ui.press("ctrl-e")?;
    expect_line(ui, 4, "gamma")?;
    ui.press("shift-down")?;
    ui.press("shift-down")?;
    ui.expect_text("doc.selection", "gamma\ndelta")?;
    choose_edit(ui, "delete-line")?;
    expect_line(ui, 3, "// beta")?;
    expect_document(ui, "alpha\nalpha\n// beta")?;
    ui.press("ctrl-z")?;
    expect_document(ui, "alpha\nalpha\n// beta\ngamma\ndelta")?;
    ui.checkpoint("lines-duplicated-and-deleted")
}

/// Every line command on the four lines, by menu, shortcut and selection.
pub fn edit_lines(ui: &mut Ui<'_>) -> Outcome {
    prepare_line_source(ui)?;
    indent_and_comment_lines(ui)?;
    ui.press("ctrl-home")?;
    ui.press("down")?;
    move_lines(ui)?;
    comment_selected_lines(ui)?;
    duplicate_and_delete_lines(ui)
}

/// Edits a script whose language comes from the optional sample module.
pub const SAMPLE_LANGUAGE: &str = "sample-language";
/// Drops the Toggle Comment shortcut while the sample selection has focus.
pub const DROPPED_SAMPLE_COMMENT: &str = "dropped-sample-comment-shortcut";
/// File opened through the system picker in the sample language scenario.
pub const SAMPLE_SOURCE: &str = "example.rws";

/// Opens and prepares the sample script for Toggle Comment with working input.
pub fn prepare_sample_language(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-alt-o")?;
    ui.choose_file(Some(SAMPLE_SOURCE))?;
    type_sample_language(ui)
}

/// Changes an open sample script and selects the result.
pub fn type_sample_language(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_text("doc.language", "sample-script")?;
    ui.expect_text("doc.source", "start")?;
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.expect_text("doc.selection", "start")?;
    ui.press("backspace")?;
    ui.type_text("<")?;
    ui.expect_text("doc.source", "<>")?;
    ui.type_text("item")?;
    ui.type_text(">")?;
    ui.expect_text("doc.source", "<item>")?;
    ui.expect_text_contains("doc.position", "Col 7")?;
    ui.press("ctrl-a")?;
    ui.expect_text("doc.selection", "<item>")
}

/// Comments the selected sample script with the editor shortcut.
pub fn comment_sample_language(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-shift-c")?;
    ui.expect_text("doc.source", "# <item>")
}

fn edit_sample_language(ui: &mut Ui<'_>) -> Outcome {
    prepare_sample_language(ui)?;
    ui.checkpoint("script-paired")?;
    comment_sample_language(ui)?;
    ui.checkpoint("script-commented")?;
    choose_edit(ui, "toggle-comment")?;
    ui.expect_text("doc.source", "<item>")?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_file(SAMPLE_SOURCE, "<item>")
}

/// Types a small Rust function and checks what the brackets, quotes and Enter
/// do on the way, then the matching bracket the cursor marks.
pub fn type_rust_and_match_brackets(ui: &mut Ui<'_>) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text("fn main(")?;
    ui.expect_text("doc.source", "fn main()")?;
    ui.type_text(")")?;
    ui.expect_text("doc.source", "fn main()")?;
    ui.expect_text_contains("doc.position", "Col 10")?;
    ui.type_text(" {")?;
    ui.expect_text("doc.source", "fn main() {}")?;
    ui.press("enter")?;
    expect_line(ui, 2, "    ")?;
    ui.expect_text_contains("doc.position", "Col 5")?;
    ui.type_text("let s = \"x")?;
    ui.expect_text("doc.source", "    let s = \"x\"")?;
    ui.type_text("\";")?;
    ui.expect_text("doc.source", "    let s = \"x\";")?;
    ui.press("enter")?;
    expect_line(ui, 3, "    ")?;
    ui.type_text("let r: &'a str;")?;
    ui.expect_text("doc.source", "    let r: &'a str;")?;
    ui.press("enter")?;
    ui.type_text("let c = ')';")?;
    ui.expect_text("doc.source", "    let c = ')';")?;
    expect_document(
        ui,
        "fn main() {\n    let s = \"x\";\n    let r: &'a str;\n    let c = ')';\n}",
    )?;
    ui.expect_text("doc.brackets", "")?;
    ui.press("end")?;
    ui.expect_text("doc.brackets", "1:11 5:1")?;
    ui.checkpoint("brackets-matched")?;
    ui.press("home")?;
    for _ in 0..8 {
        ui.press("right")?;
    }
    ui.expect_text("doc.brackets", "1:8 1:9")?;
    ui.press("right")?;
    ui.expect_text("doc.brackets", "1:8 1:9")?;
    ui.press("right")?;
    ui.expect_text("doc.brackets", "1:11 5:1")?;
    ui.press("right")?;
    ui.press("right")?;
    ui.expect_text("doc.brackets", "")?;
    ui.press("ctrl-end")?;
    ui.expect_text("doc.brackets", "1:11 5:1")?;
    // A bracket inside a character literal is not code.
    ui.press("ctrl-g")?;
    ui.type_text("4:15")?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.position", "Ln 4, Col 15")?;
    ui.expect_text("doc.brackets", "")
}

/// Edit > Toggle Comment and its shortcut give the reason a document without a
/// line comment token cannot be commented, and leave the text alone.
pub fn refuse_comment_without_token(ui: &mut Ui<'_>) -> Outcome {
    ui.click("menu.edit")?;
    ui.wait_for(
        "Toggle Comment refused without a comment token",
        |snapshot| {
            snapshot
                .find("menu.edit.toggle-comment")
                .and_then(|node| node.disabled_reason.as_ref())
                .is_some_and(|reason| reason.contains("no known line-comment syntax"))
        },
    )?;
    ui.press("escape")?;
    ui.click("doc.source")?;
    ui.press("ctrl-shift-c")?;
    ui.expect_text_contains("status.message", "no known line-comment syntax")
}

fn line_editing_and_brackets(ui: &mut Ui<'_>) -> Outcome {
    open_workspace_main(ui)?;
    edit_lines(ui)?;
    type_rust_and_match_brackets(ui)?;
    ui.press("ctrl-shift-s")?;
    ui.choose_save_path(Some("fixtures/workspace/app/src/notes.txt"))?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_text("doc.language", "")?;
    refuse_comment_without_token(ui)?;
    ui.checkpoint("comment-refused-without-token")
}

/// The light theme's keyword colour, #0433ff, where a glyph covers the pixel.
fn keyword_colour([red, green, blue]: [u8; 3]) -> bool {
    red < 60 && (20..=100).contains(&green) && blue > 210
}

/// The light theme's string colour, #036a07, where a glyph covers the pixel.
/// No other syntax colour and no editor chrome is green.
fn string_colour([red, green, blue]: [u8; 3]) -> bool {
    red < 50 && (70..=150).contains(&green) && blue < 50
}

fn rust_syntax_highlighting(ui: &mut Ui<'_>) -> Outcome {
    open_workspace_main(ui)?;
    ui.expect_text("doc.language", "rust")?;
    ui.expect_painted("doc.source", "keywords", true, keyword_colour)?;
    ui.expect_painted("doc.source", "strings", true, string_colour)?;
    ui.checkpoint("rust-highlighted")?;
    // The typed text replaces the file's only strings with an unfinished call.
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text("let total = add(1")?;
    ui.expect_painted("doc.source", "strings", false, string_colour)?;
    ui.expect_painted("doc.source", "keywords", true, keyword_colour)?;
    ui.expect_text_contains("doc.source", "let total = add(1")?;
    ui.type_text(", \"unfinished")?;
    ui.expect_painted("doc.source", "strings", true, string_colour)?;
    ui.expect_text_contains("doc.source", "let total = add(1, \"unfinished")?;
    ui.checkpoint("incomplete-code-highlighted")?;
    ui.press("ctrl-shift-s")?;
    ui.choose_save_path(Some("fixtures/workspace/app/src/notes.txt"))?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_text("doc.language", "")?;
    ui.expect_painted("doc.source", "keywords", false, keyword_colour)?;
    ui.expect_painted("doc.source", "strings", false, string_colour)?;
    ui.checkpoint("plain-text-uncoloured")
}

/// Opens the workspace fixture and the `main.rs` of its `app` binary, and
/// returns the resource of that document.
pub fn open_workspace_main(ui: &mut Ui<'_>) -> Outcome<String> {
    ui.expect_present(PROJECTS_TAB)?;
    ui.press("ctrl-o")?;
    type_project(ui, "workspace", "app")?;
    select_workspace_main(ui)
}

/// Opens the app source from an already restored workspace fixture.
pub fn select_workspace_main(ui: &mut Ui<'_>) -> Outcome<String> {
    ui.double_click(&project_node("target:app:bin:app"))?;
    ui.expect_text_contains("doc.source", "fn main() {")?;
    let (tab, _) = selected_document(ui, "projects.source")?;
    Ok(tab["doc.tab.projects.source:".len()..].to_owned())
}

/// Element id of the File > Recent Projects item; its entries add `.<n>`.
pub const RECENT_PROJECTS: &str = "menu.file.recent-projects";

/// Opens `fixtures/<directory>` with Ctrl+O and the system picker and waits
/// until the status says the project named `name` opened.
pub fn open_project(ui: &mut Ui<'_>, directory: &str, name: &str) -> Outcome {
    ui.press("ctrl-o")?;
    ui.choose_folder(Some(&format!("fixtures/{directory}")))?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_text_contains("status.message", &format!("Opened {name} ("))
    })
}

/// Waits until the projects of the last session have reopened and the
/// status says `summary`.
pub fn expect_restored_projects(ui: &mut Ui<'_>, summary: &str) -> Outcome {
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_text("status.message", summary)
    })
}

/// Chooses the File > Recent Projects entry of `fixtures/<directory>` by
/// pointer, checks that the click reached the command, and waits until the
/// status contains `status`.
pub fn reopen_recent(ui: &mut Ui<'_>, directory: &str, status: &str) -> Outcome {
    ui.click("menu.file")?;
    let suffix = format!("/fixtures/{directory}");
    let entries = format!("{RECENT_PROJECTS}.");
    let snapshot = ui.wait_for(
        &format!("a Recent Projects entry for {directory}"),
        |snapshot| {
            (snapshot.with_prefix(&entries).iter()).any(|entry| entry.label.ends_with(&suffix))
        },
    )?;
    let entry = (snapshot.with_prefix(&entries).into_iter())
        .find(|entry| entry.label.ends_with(&suffix))
        .map(|entry| entry.id.clone())
        .expect("the condition found it");
    let mark = ui.trace_mark()?;
    ui.click(&entry)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", RECENT_PROJECTS),
            ("command.executed", "projects.open-recent"),
        ],
    )?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_text_contains("status.message", status)
    })
}

/// The ids of the source document tabs from left to right.
pub fn source_tabs(ui: &mut Ui<'_>) -> Outcome<Vec<String>> {
    const PREFIX: &str = "doc.tab.projects.source:";
    let snapshot = ui.wait_for("a drawn window", |_| true)?;
    let mut tabs: Vec<_> = (snapshot.with_prefix(PREFIX).into_iter())
        .filter(|tab| !tab.id.ends_with(".close"))
        .collect();
    tabs.sort_by(|a, b| a.bounds.x.total_cmp(&b.bounds.x));
    Ok(tabs.into_iter().map(|tab| tab.id.clone()).collect())
}

/// Replaces the text of the active source document by typing `text`.
pub fn replace_source_text(ui: &mut Ui<'_>, text: &str) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text(text)?;
    ui.expect_text("doc.source", text)?;
    ui.expect_text("doc.save-state", "Modified")
}

/// Element id of the recovery dialog's Restore button.
pub const RECOVERY_RESTORE: &str = "dialog.recovery.restore";
/// Element id of the recovery dialog's Discard button.
pub const RECOVERY_DISCARD: &str = "dialog.recovery.discard";

/// Element id of the button that saves the first refused draft to a new file.
pub const DRAFT_SAVE: &str = "dialog.recovery.draft.save.0";
/// Element id of the refused-draft dialog's Close button.
pub const DRAFT_CLOSE: &str = "dialog.recovery.drafts.close";

/// Answers the recovery dialog after checking that it lists only `resource`.
/// A `dialog.` id is clicked; anything else is pressed as a key chord. The
/// trace must show that input reaching the dialog and the platform's answer.
fn answer_recovery(ui: &mut Ui<'_>, resource: &str, control: &str, restore: bool) -> Outcome {
    ui.expect_count("dialog.recovery.document.", 1)?;
    ui.expect_text("dialog.recovery.document.0", resource)?;
    ui.checkpoint("recovery-offered")?;
    let mark = ui.trace_mark()?;
    let input = if control.starts_with("dialog.") {
        ui.click(control)?;
        ("ui.mouse_down", "")
    } else {
        ui.press(control)?;
        ("ui.key_down", control)
    };
    ui.expect_absent(RECOVERY_RESTORE)?;
    let (closed, answered) = if restore {
        ("recovery.restore", "recovery.restored")
    } else {
        ("recovery.discard", "recovery.discarded")
    };
    ui.expect_trace(
        mark,
        &[input, ("dialog.closed", closed), (answered, "1 documents")],
    )
}

/// Restores the changes an interrupted session left for the source file
/// `resource` through `control`, then checks that the file's own tab shows
/// `text` with the save state `state`.
pub fn restore_recovered_source(
    ui: &mut Ui<'_>,
    resource: &str,
    control: &str,
    text: &str,
    state: &str,
) -> Outcome {
    answer_recovery(ui, resource, control, true)?;
    ui.expect_selected(&format!("doc.tab.projects.source:{resource}"), true)?;
    if text.contains('\n') {
        ui.click("doc.source")?;
        expect_document(ui, text)?;
    } else {
        ui.expect_text("doc.source", text)?;
    }
    ui.expect_text("doc.save-state", state)?;
    ui.checkpoint("recovery-restored")
}

/// Discards the changes an interrupted session left for `resource` with the
/// dialog's Discard button.
pub fn discard_recovered_source(ui: &mut Ui<'_>, resource: &str) -> Outcome {
    answer_recovery(ui, resource, RECOVERY_DISCARD, false)?;
    ui.expect_text("status.message", "Discarded unsaved changes to 1 documents")?;
    ui.checkpoint("recovery-discarded")
}

/// Changes the open file from outside the application and checks what the window shows.
fn external_changes_to_open_source(ui: &mut Ui<'_>) -> Outcome {
    const FILE: &str = "fixtures/workspace/app/src/main.rs";
    ui.expect_present(PROJECTS_TAB)?;
    ui.press("ctrl-o")?;
    type_project(ui, "workspace", "app")?;
    ui.double_click(&project_node("target:app:bin:app"))?;
    ui.expect_text_contains("doc.source", "fn main() {")?;

    ui.change_file(FILE, FileChange::Write("fn from_another_program() {}\n"))?;
    ui.expect_text_contains("doc.source", "fn from_another_program")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_text_contains("status.message", "changed on disk")?;
    ui.checkpoint("clean-buffer-refreshed")?;

    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text("mine")?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.change_file(FILE, FileChange::Replace("replaced atomically\n"))?;
    ui.expect_text("doc.save-state", "Conflict: file changed on disk")?;
    ui.expect_text("doc.save-state.severity", "warning")?;
    ui.expect_text("doc.source", "mine")?;
    ui.expect_text("status.message", "main.rs: Conflict: file changed on disk")?;
    ui.expect_tooltip(
        "status.message",
        "/app/src/main.rs: Conflict: file changed on disk",
    )?;
    ui.checkpoint("conflict-keeps-edits")?;

    ui.press("ctrl-s")?;
    ui.expect_text_contains("doc.save-state", "changed on disk; reload")?;
    ui.expect_text("doc.save-state.severity", "error")?;
    ui.expect_text_contains("doc.position", "Save failed · Ln 1, Col 5")?;
    ui.expect_text("doc.source", "mine")?;
    ui.expect_tooltip("doc.position", "changed on disk; reload")?;
    ui.checkpoint("save-refused")?;
    ui.click("menu.file")?;
    ui.click("menu.file.reload")?;
    ui.click("dialog.discard.confirm")?;
    ui.expect_text("doc.source", "replaced atomically")?;
    ui.expect_text("status.message", "Reloaded main.rs")?;
    ui.expect_text("doc.save-state", "Saved")?;

    ui.change_file(FILE, FileChange::Remove)?;
    ui.expect_text("doc.save-state", "Conflict: file deleted on disk")?;
    ui.expect_text("doc.source", "replaced atomically")?;
    ui.checkpoint("deleted-file-flagged")?;
    // Replace, not Write: a write that truncates first can be seen empty and
    // refresh the buffer instead of resolving the conflict.
    ui.change_file(FILE, FileChange::Replace("replaced atomically\n"))?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_text_contains("status.message", "matches again")?;

    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text("own save")?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_text("doc.source", "own save")?;
    ui.checkpoint("own-save-not-reported")?;

    // Undo returns the buffer to its saved text, so the ignored disk copy is adopted.
    ui.click("doc.source")?;
    ui.press("end")?;
    ui.type_text("!")?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.change_file(FILE, FileChange::Replace("written meanwhile\n"))?;
    ui.expect_text("doc.save-state", "Conflict: file changed on disk")?;
    ui.press("ctrl-z")?;
    ui.expect_text("doc.source", "written meanwhile")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.checkpoint("undo-adopts-disk-copy")
}

fn project_build_and_run(ui: &mut Ui<'_>) -> Outcome {
    ui.click("menu.file")?;
    ui.click("menu.file.open-folder")?;
    ui.expect_selected(PROJECTS_TAB, true)?;
    type_project(ui, "workspace", "app")?;

    let mark = ui.trace_mark()?;
    ui.click("toolbar.projects.build")?;
    ui.expect_selected(BUILD_OUTPUT_TAB, true)?;
    expect_task(ui, "Build workspace: succeeded")?;
    expect_build_line(ui, "Finished")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "toolbar.projects.build"),
            ("task.started", "cargo build"),
            ("task.finished", "Build workspace: succeeded"),
        ],
    )?;
    ui.checkpoint("built")?;

    ui.click(&project_node("target:app:bin:app"))?;
    ui.expect_selected(&project_node("target:app:bin:app"), true)?;
    let mark = ui.trace_mark()?;
    ui.press("f6")?;
    expect_task(ui, "Run bin app: succeeded")?;
    expect_build_line(ui, "Hello, RetroWork!")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "f6"),
            ("task.started", "cargo run -p app --bin app"),
            ("task.finished", "Run bin app: succeeded"),
        ],
    )?;
    ui.expect_text_contains("status.message", "Run bin app: succeeded")?;
    ui.checkpoint("ran")
}

fn project_diagnostics(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-o")?;
    type_project(ui, "broken", "broken")?;
    ui.click("menu.run")?;
    ui.click("menu.run.build")?;
    expect_task(ui, "Build broken: failed (exit code 101)")?;
    ui.expect_text_contains(TASK_HEADER, "1 error")?;
    expect_build_line(ui, "error: could not compile `broken`")?;
    ui.checkpoint("build-failed")?;

    ui.click(PROBLEMS_TAB)?;
    ui.expect_selected(PROBLEMS_TAB, true)?;
    let snapshot = ui.wait_for("an error in Problems", |snapshot| {
        snapshot
            .with_prefix("view.projects.problems.row.")
            .iter()
            .any(|row| {
                row.value
                    .as_deref()
                    .is_some_and(|cells| cells.starts_with("error\t"))
            })
    })?;
    let row = snapshot
        .with_prefix("view.projects.problems.row.")
        .into_iter()
        .find(|row| {
            row.value
                .as_deref()
                .is_some_and(|cells| cells.starts_with("error\t"))
        })
        .expect("the condition found it")
        .clone();
    let cells = row.value.clone().unwrap_or_default();
    if !cells.starts_with("error\tmismatched types\tsrc/main.rs:3:") {
        return Err(format!("unexpected problem: {cells:?}"));
    }
    ui.checkpoint("problems")?;

    ui.click(&row.id)?;
    ui.expect_selected(&row.id, true)?;
    let (_, title) = selected_document(ui, "projects.source")?;
    if title != "main.rs" {
        return Err(format!("expected main.rs to open, got {title:?}"));
    }
    ui.expect_text_contains("doc.position", "Ln 3,")?;
    ui.expect_text_contains("doc.source", "let count: u32 = \"three\";")?;

    ui.checkpoint("source-at-error")?;
    ui.press("ctrl-w")?;
    ui.click(&row.id)?;
    ui.expect_text_contains("doc.position", "Ln 3,")?;
    ui.checkpoint("source-reopened-at-error")?;

    ui.click(BUILD_OUTPUT_TAB)?;
    ui.expect_selected(BUILD_OUTPUT_TAB, true)?;
    ui.expect_text_contains(TASK_HEADER, "Build broken: failed")
}

fn project_tests(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-o")?;
    type_project(ui, "workspace", "app")?;

    // Clicking a package folder selects it as the scope.
    ui.click(&project_node("unit:greeter"))?;
    ui.expect_selected(&project_node("unit:greeter"), true)?;
    // Test runs bring Test Results forward; their output stays in Build Output.
    ui.press("alt-f6")?;
    ui.expect_selected(TEST_RESULTS_TAB, true)?;
    expect_label(ui, TEST_RUN, "Test greeter: succeeded; 2 passed")?;
    ui.click(BUILD_OUTPUT_TAB)?;
    expect_task(ui, "Test greeter: succeeded")?;
    expect_build_line(ui, "test result: ok.")?;
    ui.checkpoint("tests-passed")?;

    ui.click(&project_node("unit:checks"))?;
    ui.expect_selected(&project_node("unit:checks"), true)?;
    ui.click("toolbar.projects.test")?;
    ui.expect_selected(TEST_RESULTS_TAB, true)?;
    ui.click(BUILD_OUTPUT_TAB)?;
    expect_task(ui, "Test checks: failed (exit code 101)")?;
    expect_build_line(ui, "test result: FAILED. 1 passed; 1 failed")?;
    ui.checkpoint("tests-failed")?;

    ui.press("f11")?;
    expect_task(ui, "Build checks: succeeded")?;
    ui.click("menu.run")?;
    ui.click("menu.run.test")?;
    expect_label(
        ui,
        TEST_RUN,
        "Test checks: failed (exit code 101); 1 passed, 1 failed",
    )
}

/// Element id of the Build Configuration selector on the toolbar.
pub const BUILD_SELECTOR: &str = "toolbar.projects.build-configuration";
/// Element id of the Run Configuration selector on the toolbar.
pub const RUN_SELECTOR: &str = "toolbar.projects.run-configuration";
/// Element id of the Test Results tab in the bottom dock.
pub const TEST_RESULTS_TAB: &str = "dock.bottom.tab.projects.tests";
/// Element id of the field above the configurations dialog's items.
const CONFIGURATION_INPUT: &str = "view.projects.configurations.input";
/// Element id of the button that closes the configurations dialog.
const CONFIGURATIONS_CLOSE: &str = "dialog.projects.configurations.close";
/// Element id of the summary line of Test Results.
const TEST_RUN: &str = "view.projects.tests.node.run";
const TEST_ITEM: &str = "view.projects.tests.node.";

const SAVE_MANIFEST_MESSAGE: &str = "dialog.save-manifests-before-launch.message";
const SAVE_MANIFEST_CONFIRM: &str = "dialog.save-manifests-before-launch.confirm";
const SAVE_MANIFEST_CANCEL: &str = "dialog.save-manifests-before-launch.cancel";
const SAVE_LAUNCH_MESSAGE: &str = "dialog.save-before-launch.message";
const SAVE_LAUNCH_CONFIRM: &str = "dialog.save-before-launch.confirm";
const TEST_SOURCE: &str = "fixtures/test-names/alpha/tests/first.rs";
const TEST_MANIFEST: &str = "fixtures/test-names/Cargo.toml";
const PASSING_TEST: &str = "fn smoke() {}";
const FAILING_TEST: &str = "fn smoke() { assert_eq!(1, 2); }";

fn replace_cargo_test_line(ui: &mut Ui<'_>, line: &str) -> Outcome {
    ui.click("doc.source")?;
    for key in ["ctrl-home", "down", "home", "shift-end"] {
        ui.press(key)?;
    }
    ui.type_text(line)?;
    ui.expect_text("doc.source", line)?;
    ui.expect_text("doc.save-state", "Modified")
}

/// Opens a single passing test, edits it in the editor and asks to test it.
pub fn request_unsaved_cargo_test(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-o")?;
    type_project(ui, "test-names", "alpha")?;
    edit_cargo_test(ui)
}

fn edit_cargo_test(ui: &mut Ui<'_>) -> Outcome {
    let target = project_node("target:alpha:test:first");
    ui.double_click(&target)?;
    ui.expect_text("doc.source", "#[test]")?;
    ui.press("alt-f6")?;
    expect_label(ui, TEST_RUN, "Test test first: succeeded; 1 passed")?;
    test_item(ui, "passed  smoke")?;

    browse_files(ui, ".")?;
    ui.double_click(&file_node("Cargo.toml"))?;
    ui.expect_text_contains("doc.source", "# Tests with the same name")?;
    ui.press("down")?;
    ui.expect_text("doc.source", "[workspace]")?;
    ui.press("end")?;
    ui.type_text(" # edited in RetroWork")?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.click(PROJECTS_TAB)?;
    ui.double_click(&target)?;
    let original = ui.read_file(TEST_SOURCE)?;
    replace_cargo_test_line(ui, FAILING_TEST)?;
    let mark = ui.trace_mark()?;
    ui.press("alt-f6")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "alt-f6"),
            ("dialog.opened", "save-manifests-before-launch"),
        ],
    )?;
    ui.expect_text_contains(SAVE_MANIFEST_MESSAGE, "Save workspace manifests")?;
    ui.expect_text_contains(SAVE_MANIFEST_MESSAGE, "Cargo.toml")?;
    ui.expect_present(SAVE_MANIFEST_CONFIRM)?;
    ui.expect_file(TEST_SOURCE, &original)?;
    ui.expect_no_trace(mark, "task.started")
}

/// Approves the manifest phase and waits for the separate source question.
pub fn approve_cargo_manifest(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(SAVE_MANIFEST_CONFIRM)?;
    ui.expect_absent(SAVE_MANIFEST_CONFIRM)?;
    ui.expect_text_contains(SAVE_LAUNCH_MESSAGE, "alpha/tests/first.rs")?;
    ui.expect_text("status.message", "Save files before Test?")?;
    ui.expect_trace(
        mark,
        &[
            ("dialog.closed", "save-manifests-before-launch.confirm"),
            ("document.saved", "Cargo.toml"),
            ("dialog.opened", "save-before-launch"),
        ],
    )?;
    ui.expect_no_trace(mark, "task.started")
}

/// Clicks Save and Continue and requires the modal to close and Cargo to start.
pub fn approve_unsaved_cargo_test(ui: &mut Ui<'_>) -> Outcome {
    approve_source_save(
        ui,
        "alpha/tests/first.rs",
        "cargo test -p alpha --test first --profile=dev",
    )
}

fn approve_source_save(ui: &mut Ui<'_>, path: &str, invocation: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(SAVE_LAUNCH_CONFIRM)?;
    ui.expect_absent(SAVE_LAUNCH_CONFIRM)?;
    ui.expect_trace(
        mark,
        &[
            ("dialog.closed", "save-before-launch.confirm"),
            ("launch.waiting-for-saves", "Test"),
            ("document.saved", path),
            ("task.started", invocation),
        ],
    )
}

fn cargo_test_editor_revisions(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-o")?;
    type_project(ui, "test-names", "alpha")?;
    test_cargo_editor_revisions(ui)
}

/// Tests the active revisions with the `test-names` fixture open.
pub fn test_cargo_editor_revisions(ui: &mut Ui<'_>) -> Outcome {
    edit_cargo_test(ui)?;
    ui.checkpoint("save-question")?;
    let original = ui.read_file(TEST_SOURCE)?;
    let manifest = ui.read_file(TEST_MANIFEST)?;
    let mark = ui.trace_mark()?;
    ui.click(SAVE_MANIFEST_CANCEL)?;
    ui.expect_absent(SAVE_MANIFEST_CONFIRM)?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.expect_file(TEST_SOURCE, &original)?;
    ui.expect_file(TEST_MANIFEST, &manifest)?;
    ui.expect_trace(
        mark,
        &[("dialog.closed", "save-manifests-before-launch.cancel")],
    )?;
    ui.expect_no_trace(mark, "task.started")?;
    ui.checkpoint("cancelled")?;

    ui.click("toolbar.projects.test")?;
    ui.expect_text_contains(SAVE_MANIFEST_MESSAGE, "Save workspace manifests")?;
    approve_cargo_manifest(ui)?;
    ui.expect_file(TEST_SOURCE, &original)?;
    ui.checkpoint("source-save-question")?;
    approve_unsaved_cargo_test(ui)?;
    expect_label(
        ui,
        TEST_RUN,
        "Test test first: failed (exit code 101); 0 passed, 1 failed",
    )?;
    test_item(ui, "assertion `left == right` failed")?;
    ui.expect_file(TEST_SOURCE, &original.replace(PASSING_TEST, FAILING_TEST))?;
    ui.expect_file(
        TEST_MANIFEST,
        &manifest.replace("[workspace]", "[workspace] # edited in RetroWork"),
    )?;
    ui.checkpoint("edited-test-failed")?;

    replace_cargo_test_line(ui, PASSING_TEST)?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-shift-f6")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "ctrl-shift-f6"),
            ("dialog.opened", "save-before-launch"),
        ],
    )?;
    approve_unsaved_cargo_test(ui)?;
    expect_label(ui, TEST_RUN, "Test test first: succeeded; 1 passed")?;
    test_item(ui, "passed  smoke")?;
    ui.expect_file(TEST_SOURCE, &original)?;
    ui.checkpoint("repaired-test-passed")
}

fn configuration_item(item: &str) -> String {
    format!("view.projects.configurations.node.{item}")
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

/// Waits for a Test Results item labelled `label` and returns its id.
fn test_item(ui: &mut Ui<'_>, label: &str) -> Outcome<String> {
    let snapshot = ui.allowing(CARGO_PATIENCE, |ui| {
        ui.wait_for(&format!("a Test Results item {label:?}"), |snapshot| {
            (snapshot.with_prefix(TEST_ITEM).iter()).any(|item| item.label == label)
        })
    })?;
    Ok((snapshot.with_prefix(TEST_ITEM).into_iter())
        .find(|item| item.label == label)
        .expect("the condition found it")
        .id
        .clone())
}

/// Selects configurations dialog item `item`, types `text` into the field
/// above the items, and waits until item `shown` reads `label`.
fn type_configuration(
    ui: &mut Ui<'_>,
    item: &str,
    text: &str,
    (shown, label): (&str, &str),
) -> Outcome {
    submit_configuration(ui, item, text)?;
    expect_label(ui, &configuration_item(shown), label)
}

/// Submits an edit through the dialog without waiting for it to be saved.
fn submit_configuration(ui: &mut Ui<'_>, item: &str, text: &str) -> Outcome {
    ui.click(&configuration_item(item))?;
    ui.expect_selected(&configuration_item(item), true)?;
    ui.click(CONFIGURATION_INPUT)?;
    ui.expect_focused(CONFIGURATION_INPUT)?;
    ui.press("ctrl-a")?;
    ui.type_text(text)?;
    ui.press("enter")
}

/// Selects dialog item `other` and waits until the field above the items is
/// empty and no element shows `value`, a machine-local value just entered.
fn expect_value_hidden(ui: &mut Ui<'_>, other: &str, value: &str) -> Outcome {
    ui.click(&configuration_item(other))?;
    ui.expect_selected(&configuration_item(other), true)?;
    ui.expect_text(CONFIGURATION_INPUT, "")?;
    ui.wait_for(&format!("no element showing {value:?}"), |snapshot| {
        !(snapshot.nodes.iter()).any(|node| {
            node.label.contains(value)
                || node
                    .value
                    .as_deref()
                    .is_some_and(|text| text.contains(value))
        })
    })
    .map(drop)
}

/// Opens toolbar selector `selector` with the pointer, picks its choice
/// `choice`, and waits until the selector shows `label`.
fn pick(ui: &mut Ui<'_>, selector: &str, choice: &str, label: &str) -> Outcome {
    let item = format!("{selector}.{choice}");
    ui.click(selector)?;
    let mark = ui.trace_mark()?;
    ui.click(&item)?;
    ui.expect_absent(&item)?;
    ui.expect_text(selector, label)?;
    ui.expect_trace(
        mark,
        &[("ui.activate", selector), ("configuration.selected", label)],
    )
}

/// Closes the configurations dialog with its Close button.
fn close_configurations(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(CONFIGURATIONS_CLOSE)?;
    ui.expect_absent(CONFIGURATIONS_CLOSE)?;
    ui.expect_trace(mark, &[("view.closed", "projects.configurations")])
}

/// Source test gutter actions against the workspace's real Cargo targets.
pub const SOURCE_TESTS: &str = "rust-tests-from-gutter";
/// A deliberately misaimed gutter click runs the sibling test.
pub const WRONG_SOURCE_TEST: &str = "misaimed-rust-test-gutter";
const SOURCE_TEST_ACTION: &str = "doc.gutter-action.2";
const SIBLING_TEST_ACTION: &str = "doc.gutter-action.7";
const RUN_GUTTER_TEST: &str = "context.gutter.rust-test.run";
const DEBUG_GUTTER_TEST: &str = "context.gutter.rust-test.debug";
const POINTED_TEST_FILTER: &str = "-- same_case --exact";
const UNIT_SOURCE_TARGET: &str = "target:source-tests:lib:source_tests";
const INTEGRATION_SOURCE_TARGET: &str = "target:source-tests:test:probe";

/// Opens the unit test fixture and places the caret inside the sibling test.
/// Waits for analysis to be ready and both gutter buttons to settle before input.
fn prepare_source_tests(ui: &mut Ui<'_>) -> Outcome<UiSnapshot> {
    ui.double_click(&project_node(UNIT_SOURCE_TARGET))?;
    place_cursor(ui, 8, 6)?;
    let previous = Cell::new(None);
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.wait_for(
            "Rust analysis to be ready and both unit test gutter buttons to settle",
            |frame| {
                // A new analysis cycle clears the runnables that back the gutter buttons.
                let bounds = if frame.text(ANALYSIS_STATUS) == Some("Analysis ready") {
                    unit_test_gutter_bounds(frame)
                } else {
                    None
                };
                let last = previous.replace(bounds);
                bounds.is_some() && bounds == last
            },
        )
    })
}

/// Finds the visible portions of the intended and sibling buttons in one frame.
fn unit_test_gutter_bounds(frame: &UiSnapshot) -> Option<[Rect; 2]> {
    Some([
        frame.find(SOURCE_TEST_ACTION)?.visible?,
        frame.find(SIBLING_TEST_ACTION)?.visible?,
    ])
}

/// Runs the test whose gutter menu is open and returns the trace mark before the click.
fn run_gutter_test(ui: &mut Ui<'_>) -> Outcome<u64> {
    let mark = ui.trace_mark()?;
    ui.click(RUN_GUTTER_TEST)?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_trace(mark, &[("task.finished", "")])
    })?;
    Ok(mark)
}

/// Sends a gutter click to the sibling test and reports the mismatch once the
/// trace shows the sibling ran and the intended test did not.
pub fn detect_wrong_source_test(driver: &mut dyn UiDriver) -> Outcome<String> {
    let frame = prepare_source_tests(&mut Ui::new(driver))?;
    let [(x, y), (sibling_x, sibling_y)] = unit_test_gutter_bounds(&frame)
        .expect("preparation found both visible buttons")
        .map(|bounds| bounds.center());
    let fault = Fault::MisaimPointer {
        dx: sibling_x - x,
        dy: sibling_y - y,
    };
    let mut broken = Sabotage::new(driver, fault, Duration::from_millis(1500));
    Ui::new(&mut broken).click_at(x, y)?;

    let mut ui = Ui::new(driver);
    ui.expect_trace(frame.trace_seq, &[("ui.activate", SIBLING_TEST_ACTION)])?;
    let mark = run_gutter_test(&mut ui)?;
    ui.expect_trace(mark, &[("task.started", "-- same_case_extra --exact")])?;
    ui.expect_trace_count(mark, "task.started", POINTED_TEST_FILTER, 0)?;
    Ok("Run Test launched the sibling `same_case_extra` while `same_case` was expected".into())
}

/// Exercises source test launch, error navigation, save and rerun, and Cargo configuration.
pub fn exercise_source_tests(ui: &mut Ui<'_>) -> Outcome {
    prepare_source_tests(ui)?;
    ui.expect_selected("doc.gutter.2", false)?;
    ui.click(SOURCE_TEST_ACTION)?;
    ui.expect_selected("doc.gutter.2", false)?;
    expect_label(ui, RUN_GUTTER_TEST, "Run Test")?;
    expect_label(ui, DEBUG_GUTTER_TEST, "Debug Test")?;
    ui.expect_text_contains("doc.position", "Ln 8, Col 6")?;
    ui.checkpoint("test-gutter-menu")?;
    let mark = run_gutter_test(ui)?;
    ui.expect_trace_count(mark, "task.started", POINTED_TEST_FILTER, 1)?;
    ui.expect_trace_count(mark, "task.started", "", 1)?;
    expect_label(
        ui,
        TEST_RUN,
        "Test lib source_tests · same_case: failed (exit code 101); 0 passed, 1 failed",
    )?;
    let failure = test_item(ui, "FAILED  same_case  src/lib.rs:3:5")?;
    ui.click(PROJECTS_TAB)?;
    ui.double_click(&project_node(INTEGRATION_SOURCE_TARGET))?;
    ui.expect_tooltip("status.message", "tests/probe.rs")?;
    ui.click(TEST_RESULTS_TAB)?;
    ui.double_click(&format!("{failure}:location"))?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 5")?;
    ui.expect_text_contains("doc.source", "assert_eq!(1, 2)")?;
    ui.checkpoint("unit-failure-opened")?;

    ui.press("home")?;
    ui.press("shift-end")?;
    ui.type_text("assert_eq!(1, 1);")?;
    let cancelled = ui.trace_mark()?;
    request_rerun_shortcut(ui)?;
    ui.click(RERUN_CONFIRM)?;
    ui.click("dialog.save-before-launch.cancel")?;
    ui.expect_no_trace(cancelled, "task.started")?;
    ui.expect_text("doc.save-state", "Modified")?;

    let retry = ui.trace_mark()?;
    request_rerun_shortcut(ui)?;
    ui.click(RERUN_CONFIRM)?;
    ui.click(SAVE_LAUNCH_CONFIRM)?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_trace(
            retry,
            &[
                ("task.started", "-- same_case --exact"),
                ("task.finished", "succeeded"),
            ],
        )
    })?;
    expect_label(
        ui,
        TEST_RUN,
        "Test lib source_tests · same_case: succeeded; 1 passed",
    )?;
    test_item(ui, "passed  same_case")?;
    ui.checkpoint("unit-rerun-passed")?;

    ui.click("menu.run")?;
    ui.click("menu.run.run-configuration.Integration case")?;
    ui.expect_text(RUN_SELECTOR, "Integration case")?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.expect_present(SOURCE_TEST_ACTION)
    })?;
    ui.click(SOURCE_TEST_ACTION)?;
    let menu = ui.visible("context.gutter.rust-test")?.bounds;
    for action in [RUN_GUTTER_TEST, DEBUG_GUTTER_TEST] {
        let reason = format!("{action}.reason");
        ui.expect_text_contains(&reason, "selects a different Cargo target")?;
        let reason = ui.visible(&reason)?.bounds;
        if reason.x + reason.width > menu.x + menu.width {
            return Err(format!(
                "The disabled reason for {action} extends past the gutter menu"
            ));
        }
    }
    ui.checkpoint("incompatible-run-configuration")?;
    ui.press("escape")?;

    ui.click(PROJECTS_TAB)?;
    ui.double_click(&project_node(INTEGRATION_SOURCE_TARGET))?;
    place_cursor(ui, 10, 6)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.expect_present(SOURCE_TEST_ACTION)
    })?;
    let mark = ui.trace_mark()?;
    ui.click(SOURCE_TEST_ACTION)?;
    ui.click(RUN_GUTTER_TEST)?;
    expect_label(
        ui,
        TEST_RUN,
        "Test test probe · same_case: succeeded; 1 passed",
    )?;
    test_item(ui, "passed  same_case")?;
    for part in [
        "--test probe --features=checks,runnable",
        "--test-threads 2 --exact --include-ignored same_case",
    ] {
        ui.expect_trace_count(mark, "task.started", part, 1)?;
    }
    ui.expect_file("fixtures/source-tests/integration-ran", "selected")?;
    if ui.read_file("fixtures/source-tests/sibling-ran").is_ok() {
        return Err("the sibling integration test ran".into());
    }
    ui.checkpoint("configured-integration-passed")
}

fn source_tests(ui: &mut Ui<'_>) -> Outcome {
    exercise_source_tests(ui)?;
    exercise_source_test_debug(ui)?;
    exercise_source_test_error(ui)?;
    exercise_parallel_test_output(ui)
}

/// Starts the same configured test in the debugger and continues from a real breakpoint.
pub fn exercise_source_test_debug(ui: &mut Ui<'_>) -> Outcome {
    ui.change_file("fixtures/source-tests/integration-ran", FileChange::Remove)?;
    let mark = ui.trace_mark()?;
    ui.click("doc.gutter.5")?;
    ui.expect_text_contains("doc.gutter.5", "Unverified breakpoint")?;
    ui.click(SOURCE_TEST_ACTION)?;
    ui.click(DEBUG_GUTTER_TEST)?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_trace(
            mark,
            &[
                ("debug.breakpoint", "added line 5"),
                ("task.started", "--test probe --features=checks,runnable"),
                ("debug.starting", ""),
                ("debug.location", "tests/probe.rs:5"),
            ],
        )
    })?;
    ui.expect_text_contains("doc.gutter.5", "Current execution line")?;
    ui.checkpoint("configured-test-debugging")?;
    ui.press("f8")?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_trace(mark, &[("debug.ended", "")])
    })?;
    ui.expect_file("fixtures/source-tests/integration-ran", "selected")?;
    if ui.read_file("fixtures/source-tests/sibling-ran").is_ok() {
        return Err("the sibling integration test ran under the debugger".into());
    }
    Ok(())
}

/// Navigates to the declaration when libtest reports a failure without a panic location.
pub fn exercise_source_test_error(ui: &mut Ui<'_>) -> Outcome {
    ui.click("doc.gutter-action.15")?;
    ui.click(RUN_GUTTER_TEST)?;
    expect_label(ui, TEST_RUN, "Test test probe · returns_error: failed")?;
    let result = test_item(ui, "FAILED  returns_error  tests/probe.rs:15:1")?;
    ui.click(PROJECTS_TAB)?;
    ui.double_click(&project_node(UNIT_SOURCE_TARGET))?;
    ui.click(TEST_RESULTS_TAB)?;
    ui.double_click(&format!("{result}:location"))?;
    ui.expect_text_contains("doc.position", "Ln 15, Col 1")?;
    ui.expect_text_contains("doc.source", "fn returns_error()")?;
    ui.checkpoint("returned-error-opened")?;

    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.click("menu.run.rerun-failed-tests")?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_trace(
            mark,
            &[
                ("task.started", "--test probe --features=checks,runnable"),
                ("task.finished", "returns_error: failed"),
            ],
        )
    })?;
    test_item(ui, "FAILED  returns_error  tests/probe.rs:15:1").map(drop)
}

/// Shows parsed captured results and the raw transcript for uncaptured panics.
pub fn exercise_parallel_test_output(ui: &mut Ui<'_>) -> Outcome {
    ui.click("menu.run")?;
    ui.click("menu.run.run-configuration.Parallel captured")?;
    ui.click("menu.run")?;
    ui.click("menu.run.run")?;
    expect_label(
        ui,
        TEST_RUN,
        "Test test parallel: failed (exit code 101); 1 passed, 2 failed",
    )?;
    test_item(ui, "passed  three")?;
    test_item(ui, "FAILED  one  tests/parallel.rs:17:47")?;
    test_item(ui, "FAILED  two  tests/parallel.rs:17:47")?;
    ui.checkpoint("parallel-captured-results")?;

    ui.click("menu.run")?;
    ui.click("menu.run.run-configuration.Parallel output")?;
    ui.click("menu.run")?;
    ui.click("menu.run.run")?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.wait_for(
            "incomplete test output and the reported suite totals",
            |snapshot| {
                snapshot.with_prefix(TEST_ITEM).iter().any(|item| {
                    item.label.contains("the suite reported 1 passed, 2 failed")
                        && item.label.contains("test output is incomplete")
                })
            },
        )
        .map(drop)
    })?;
    ui.checkpoint("parallel-uncaptured-incomplete")?;
    ui.click(BUILD_OUTPUT_TAB)?;
    expect_stopped_output(
        ui,
        &[
            "first parallel panic",
            "second parallel panic",
            "fragment from",
        ],
    )?;
    ui.checkpoint("parallel-uncaptured-raw")
}

/// Native cursor launch and cross-project rerun workflow.
pub const CURSOR_RUN: &str = "rust-cursor-run-and-rerun";
/// Dropping the rerun shortcut must prevent its confirmation from opening.
pub const DROPPED_RERUN_SHORTCUT: &str = "dropped-rerun-last-shortcut";

const RUN_CURSOR: &str = "menu.run.run-at-cursor";
const TEST_CURSOR: &str = "menu.run.test-at-cursor";
const RERUN_MESSAGE: &str = "dialog.rerun-last.message";
const RERUN_CONFIRM: &str = "dialog.rerun-last.confirm";
const RERUN_CANCEL: &str = "dialog.rerun-last.cancel";

fn wait_for_cursor_menu(ui: &mut Ui<'_>, item: &str, reason: Option<&str>) -> Outcome {
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.wait_for(
            &format!("{item} with availability {reason:?}"),
            |snapshot| {
                snapshot.find(item).is_some_and(|node| match reason {
                    None => node.disabled_reason.is_none(),
                    Some(reason) => node
                        .disabled_reason
                        .as_ref()
                        .is_some_and(|shown| shown.contains(reason)),
                })
            },
        )
    })
    .map(drop)
}

fn choose_cursor_action(ui: &mut Ui<'_>, item: &str, command: &str, invocation: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    wait_for_cursor_menu(ui, item, None)?;
    ui.click(item)?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_trace(
            mark,
            &[
                ("ui.activate", item),
                ("command.executed", command),
                ("task.started", invocation),
                ("task.finished", ""),
            ],
        )
    })?;
    ui.expect_selected(TEST_RESULTS_TAB, true)
}

const CURSOR_TEST: &str = "tests::answer_is_positive";
const CURSOR_TEST_RESULT: &str = "Test lib checks · tests::answer_is_positive: succeeded; 1 passed";

fn run_cursor_function(ui: &mut Ui<'_>) -> Outcome {
    place_cursor(ui, 9, 12)?;
    choose_cursor_action(
        ui,
        RUN_CURSOR,
        "rust.run-at-cursor",
        "-- tests::answer_is_positive --exact",
    )?;
    expect_label(ui, TEST_RUN, CURSOR_TEST_RESULT)?;
    test_item(ui, "passed  tests::answer_is_positive").map(drop)
}

fn open_cursor_tests(ui: &mut Ui<'_>) -> Outcome {
    open_workspace_main(ui)?;
    ui.double_click(&project_node("target:checks:lib:checks"))?;
    ui.expect_text_contains("doc.source", "pub fn answer()")
}

/// Starts the test that the shortcut would rerun in the dropped-input control.
pub fn prepare_rerun_shortcut(ui: &mut Ui<'_>) -> Outcome {
    open_cursor_tests(ui)?;
    run_cursor_function(ui)
}

/// Opens the preview using the registered shortcut and waits for its input trace.
pub fn request_rerun_shortcut(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-f6")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "ctrl-f6"),
            ("command.executed", "projects.rerun-last"),
            ("dialog.opened", "rerun-last"),
        ],
    )
}

fn cursor_run_and_rerun(ui: &mut Ui<'_>) -> Outcome {
    open_cursor_tests(ui)?;
    place_cursor(ui, 2, 8)?;
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    wait_for_cursor_menu(
        ui,
        RUN_CURSOR,
        Some("no runnable test or main function contains the cursor"),
    )?;
    expect_disabled(ui, "menu.run", "test-at-cursor", "no runnable")?;
    expect_disabled(ui, "menu.run", "rerun-last", "no run or test has started")?;
    ui.checkpoint("cursor-menu-disabled")?;
    ui.click(TEST_CURSOR)?;
    ui.expect_no_trace(mark, "task.started")?;

    run_cursor_function(ui)?;
    ui.checkpoint("cursor-test-function")?;

    place_cursor(ui, 6, 6)?;
    choose_cursor_action(
        ui,
        TEST_CURSOR,
        "rust.test-at-cursor",
        "tests::answer_is_forty_two tests::answer_is_positive --exact",
    )?;
    expect_label(
        ui,
        TEST_RUN,
        "Test lib checks · tests: failed (exit code 101); 1 passed, 1 failed",
    )?;
    ui.checkpoint("cursor-test-module")?;

    select_workspace_main(ui)?;
    place_cursor(ui, 2, 8)?;
    choose_cursor_action(
        ui,
        RUN_CURSOR,
        "rust.run-at-cursor",
        "cargo run -p app --bin app",
    )?;
    expect_label(ui, TEST_RUN, "Run bin app · main: succeeded")?;
    ui.checkpoint("cursor-main")?;
    ui.click(BUILD_OUTPUT_TAB)?;
    expect_build_line(ui, "Hello, RetroWork!")?;

    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.click("menu.run.rerun-tests")?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_trace(
            mark,
            &[
                (
                    "task.started",
                    "tests::answer_is_forty_two tests::answer_is_positive --exact",
                ),
                ("task.finished", "Test lib checks · tests: failed"),
            ],
        )
    })?;
    expect_label(
        ui,
        TEST_RUN,
        "Test lib checks · tests: failed (exit code 101); 1 passed, 1 failed",
    )?;

    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.click("menu.run.rerun-failed-tests")?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_trace(
            mark,
            &[
                ("task.started", "--exact tests::answer_is_forty_two"),
                ("task.finished", ""),
            ],
        )
    })?;
    request_rerun_shortcut(ui)?;
    ui.expect_text_contains(RERUN_MESSAGE, "Tests: tests::answer_is_forty_two")?;
    ui.checkpoint("rerun-failed-selection")?;
    ui.click(RERUN_CANCEL)?;
    ui.expect_absent(RERUN_MESSAGE)?;

    ui.double_click(&project_node("target:checks:lib:checks"))?;
    place_cursor(ui, 6, 6)?;
    choose_cursor_action(
        ui,
        TEST_CURSOR,
        "rust.test-at-cursor",
        "tests::answer_is_forty_two tests::answer_is_positive --exact",
    )?;
    let failed = test_item(
        ui,
        "FAILED  tests::answer_is_forty_two  checks/src/lib.rs:14:9",
    )?;
    ui.click(&failed)?;
    ui.expect_text(&failed, "collapsed")?;
    let selected = test_item(ui, "passed  tests::answer_is_positive")?;
    ui.click(&selected)?;
    ui.expect_selected(&selected, true)?;
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.click("menu.run.rerun-tests")?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_trace(
            mark,
            &[
                ("task.started", "--exact tests::answer_is_positive"),
                ("task.finished", ""),
            ],
        )
    })?;
    ui.click("menu.run")?;
    ui.click("menu.run.build-configuration.Release")?;
    ui.expect_text(BUILD_SELECTOR, "Release")?;
    ui.click(&project_node("project"))?;
    ui.expect_text(&project_node("project"), "collapsed")?;
    open_project(ui, "test-names", "test-names")?;
    ui.double_click("view.projects.tree.node.p2/target:alpha:test:first")?;
    ui.expect_text_contains("doc.source", "#[test]")?;

    let cancelled = ui.trace_mark()?;
    request_rerun_shortcut(ui)?;
    ui.expect_text_contains(RERUN_MESSAGE, &format!("Tests: {CURSOR_TEST}"))?;
    ui.expect_text_contains(RERUN_MESSAGE, "Project: workspace")?;
    ui.expect_text_contains(RERUN_MESSAGE, "Configuration: Debug")?;
    ui.checkpoint("rerun-original-context")?;
    ui.click(RERUN_CANCEL)?;
    ui.expect_absent(RERUN_MESSAGE)?;
    ui.expect_no_trace(cancelled, "task.started")?;
    ui.expect_text_contains("doc.source", "#[test]")?;

    let accepted = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.click("menu.run.rerun-last")?;
    ui.expect_trace(
        accepted,
        &[
            ("ui.activate", "menu.run.rerun-last"),
            ("command.executed", "projects.rerun-last"),
            ("dialog.opened", "rerun-last"),
        ],
    )?;
    ui.expect_text_contains(RERUN_MESSAGE, "Configuration: Debug")?;
    ui.expect_no_trace(accepted, "task.started")?;
    ui.click(RERUN_CONFIRM)?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_trace(accepted, &[
            ("dialog.closed", "rerun-last.confirm"),
            ("task.started", "cargo test -p checks --lib --profile=dev --message-format=json --color never --"),
            ("task.finished", "Test lib checks: succeeded"),
        ])
    })?;
    ui.expect_text(BUILD_SELECTOR, "Release")?;
    ui.expect_text_contains("doc.source", "#[test]")?;
    expect_label(
        ui,
        TEST_RUN,
        "Test lib checks: succeeded; 1 passed, 0 failed",
    )?;
    test_item(ui, "passed  tests::answer_is_positive")?;
    ui.checkpoint("rerun-original-result")
}

fn cargo_configuration_and_test_results(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-o")?;
    type_project(ui, "workspace", "app")?;
    configure_cargo_and_inspect_tests(ui)
}

/// With the `workspace` fixture open as the only project, inspects each
/// test in Test Results and configures Cargo actions with build and run
/// configurations through the toolbar selectors, the Run menu and the
/// configurations dialog.
pub fn configure_cargo_and_inspect_tests(ui: &mut Ui<'_>) -> Outcome {
    // Every Cargo project starts with Debug; Run runs the selected target.
    ui.expect_text(BUILD_SELECTOR, "Debug")?;
    ui.expect_text(RUN_SELECTOR, "Selection: workspace")?;
    ui.checkpoint("configurations")?;

    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("unit:checks"))?;
    ui.expect_selected(&project_node("unit:checks"), true)?;
    ui.press("alt-f6")?;
    ui.expect_selected(TEST_RESULTS_TAB, true)?;
    expect_label(
        ui,
        TEST_RUN,
        "Test checks: failed (exit code 101); 1 passed, 1 failed, 0 ignored",
    )?;
    test_item(ui, "passed  tests::answer_is_positive")?;
    let failed = test_item(
        ui,
        "FAILED  tests::answer_is_forty_two  checks/src/lib.rs:14:9",
    )?;
    test_item(ui, "assertion `left == right` failed")?;
    ui.checkpoint("test-failed")?;

    // The failure's place opens in the editor.
    ui.double_click(&format!("{failed}:location"))?;
    let (_, title) = selected_document(ui, "projects.source")?;
    if title != "lib.rs" {
        return Err(format!("expected lib.rs to open, got {title:?}"));
    }
    ui.expect_text_contains("doc.position", "Ln 14, Col 9")?;
    ui.checkpoint("failure-opened")?;

    // Rerunning stays in the tested package although Projects selects
    // another, and runs only the failure's target.
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("unit:app"))?;
    ui.expect_selected(&project_node("unit:app"), true)?;
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.click("menu.run.rerun-failed-tests")?;
    expect_label(
        ui,
        TEST_RUN,
        "Test lib checks: failed (exit code 101); 0 passed, 1 failed",
    )?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.run.rerun-failed-tests"),
            ("command.executed", "projects.rerun-failed-tests"),
            (
                "task.started",
                "cargo test -p checks --lib --profile=dev --message-format=json --color never -- tests::answer_is_forty_two --exact",
            ),
            ("task.finished", "Test lib checks: failed (exit code 101)"),
        ],
    )?;
    ui.click(TEST_RESULTS_TAB)?;
    ui.expect_selected(TEST_RESULTS_TAB, true)?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-shift-f6")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "ctrl-shift-f6"),
            ("command.executed", "projects.rerun-failed-tests"),
            ("task.started", "-- tests::answer_is_forty_two --exact"),
            ("task.finished", "Test lib checks: failed (exit code 101)"),
        ],
    )?;
    expect_label(
        ui,
        TEST_RUN,
        "Test lib checks: failed (exit code 101); 0 passed, 1 failed",
    )?;
    ui.checkpoint("failed-test-rerun")?;

    // The dialog adds the feature that fixes the test to Release.
    let mark = ui.trace_mark()?;
    ui.press("alt-shift-f10")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "alt-shift-f10"),
            ("command.executed", "projects.edit-configurations"),
            ("dialog.opened", "projects.configurations"),
        ],
    )?;
    expect_label(ui, &configuration_item("b/Debug"), "Debug (active)")?;
    ui.click(&configuration_item("b/Release"))?;
    ui.click(&configuration_item("b/Release/set/features"))?;
    ui.double_click(&configuration_item("b/Release/set/features/0"))?;
    expect_label(
        ui,
        &configuration_item("b/Release/set/features/0"),
        "[x] checks/fixed",
    )?;
    expect_label(
        ui,
        &configuration_item("b/Release/set/features"),
        "Features: checks/fixed  [shared]",
    )?;
    ui.checkpoint("configured")?;
    ui.click(&configuration_item("b/Release/set/features"))?;
    ui.click(&configuration_item("b/Release"))?;
    ui.expect_absent(&configuration_item("b/Release/set/features"))?;
    close_configurations(ui)?;

    // The Run menu makes Release active; Test uses it.
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.expect_text("menu.run.build-configuration", "Debug")?;
    ui.expect_present("menu.run.run-configuration.selected-target")?;
    ui.checkpoint("run-menu-choices")?;
    ui.click("menu.run.build-configuration.Release")?;
    ui.expect_text(BUILD_SELECTOR, "Release")?;
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("unit:checks"))?;
    ui.click("toolbar.projects.test")?;
    expect_label(
        ui,
        TEST_RUN,
        "Test checks: succeeded; 2 passed, 0 failed, 0 ignored",
    )?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.run.build-configuration"),
            ("configuration.selected", "Build configuration: Release"),
            ("ui.activate", "toolbar.projects.test"),
            (
                "task.started",
                "cargo test -p checks --release --features=checks/fixed --message-format=json --color never",
            ),
        ],
    )?;
    ui.checkpoint("configured-tests-passed")?;

    // Rerun Tests by keyboard runs only the selected test.
    let passed = test_item(ui, "passed  tests::answer_is_positive")?;
    ui.click(&passed)?;
    ui.expect_selected(&passed, true)?;
    let mark = ui.trace_mark()?;
    ui.press("shift-f6")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "shift-f6"),
            ("command.executed", "projects.rerun-tests"),
            (
                "task.started",
                "--lib --release --features=checks/fixed --message-format=json --color never -- tests::answer_is_positive --exact",
            ),
            ("task.finished", "Test lib checks: succeeded"),
        ],
    )?;
    expect_label(
        ui,
        TEST_RUN,
        "Test lib checks: succeeded; 1 passed, 0 failed, 0 ignored",
    )?;

    // With the summary selected, Rerun Tests repeats the whole last run.
    ui.click(TEST_RUN)?;
    ui.expect_selected(TEST_RUN, true)?;
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.click("menu.run.rerun-tests")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.run.rerun-tests"),
            ("command.executed", "projects.rerun-tests"),
            (
                "task.started",
                "--lib --release --features=checks/fixed --message-format=json --color never -- tests::answer_is_positive --exact",
            ),
            ("task.finished", "Test lib checks: succeeded"),
        ],
    )?;
    expect_label(
        ui,
        TEST_RUN,
        "Test lib checks: succeeded; 1 passed, 0 failed, 0 ignored",
    )?;

    // A run configuration of the selected target passes program arguments
    // and an environment value of this machine, with Debug pinned.
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("target:slow:bin:slow"))?;
    ui.expect_selected(&project_node("target:slow:bin:slow"), true)?;
    ui.click("menu.run")?;
    ui.click("menu.run.edit-configurations")?;
    ui.double_click(&configuration_item("r-new"))?;
    expect_label(ui, &configuration_item("r/slow"), "slow")?;
    ui.click(&configuration_item("r/slow"))?;
    let mark = ui.trace_mark()?;
    submit_configuration(ui, "r/slow/arguments", "--greeting \"two words\"")?;
    let environment = configuration_item("r/slow/local-env");
    ui.click(&environment)?;
    ui.expect_selected(&environment, true)?;
    ui.click(CONFIGURATION_INPUT)?;
    ui.press("end")?;
    ui.expect_trace(mark, &[("ui.key_down", "enter"), ("ui.key_down", "end")])?;
    ui.checkpoint("argument-input")?;
    expect_label(
        ui,
        &configuration_item("r/slow/arguments"),
        "Arguments: --greeting 'two words'  [shared]",
    )?;
    type_configuration(
        ui,
        "r/slow/local-env",
        "SLOW_GREETING=hello",
        (
            "r/slow/local-env",
            "Environment on this machine: SLOW_GREETING (values hidden)  [this machine]",
        ),
    )?;
    expect_value_hidden(ui, "r/slow/arguments", "SLOW_GREETING=hello")?;
    ui.click(&configuration_item("r/slow/build"))?;
    ui.double_click(&configuration_item("r/slow/build/0"))?;
    expect_label(
        ui,
        &configuration_item("r/slow/build"),
        "Build configuration: Debug  [shared]",
    )?;
    ui.click(&configuration_item("r/slow/build"))?;
    ui.double_click(&configuration_item("r/slow/use"))?;
    expect_label(ui, &configuration_item("r/slow"), "slow (active)")?;
    ui.checkpoint("run-configuration")?;
    close_configurations(ui)?;
    ui.expect_text(RUN_SELECTOR, "slow")?;

    // Run launches the run configuration whatever Projects selects.
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("unit:app"))?;
    ui.press("f6")?;
    // The program prints what it was given before its first tick.
    expect_build_line(ui, "tick ")?;
    ui.press("ctrl-f2")?;
    expect_task(ui, "Run bin slow: cancelled")?;
    expect_stopped_output(
        ui,
        &[
            "Configuration: Debug (run configuration slow)",
            "SLOW_GREETING=<value on this machine>",
            "cargo run -p slow --bin slow --profile=dev --message-format=json --color never -- --greeting 'two words'",
            "arguments: --greeting | two words",
            "greeting: hello",
        ],
    )?;
    ui.checkpoint("arguments-reached-program")?;

    // The dialog renames, duplicates and deletes run configurations.
    ui.press("alt-shift-f10")?;
    type_configuration(
        ui,
        "r/slow/name",
        "Slow greeting",
        ("r/Slow greeting", "Slow greeting (active)"),
    )?;
    ui.click(&configuration_item("r/Slow greeting"))?;
    ui.double_click(&configuration_item("r/Slow greeting/duplicate"))?;
    expect_label(
        ui,
        &configuration_item("r/Slow greeting copy"),
        "Slow greeting copy",
    )?;
    ui.click(&configuration_item("r/Slow greeting"))?;
    ui.click(&configuration_item("r/Slow greeting copy"))?;
    ui.double_click(&configuration_item("r/Slow greeting copy/delete"))?;
    ui.expect_absent(&configuration_item("r/Slow greeting copy"))?;
    ui.checkpoint("renamed-duplicated-deleted")?;
    close_configurations(ui)?;
    ui.expect_text(RUN_SELECTOR, "Slow greeting")?;

    // The Run menu and the toolbar selectors switch run configurations; the
    // build selector goes back to Debug.
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.expect_text("menu.run.run-configuration", "Slow greeting")?;
    ui.click("menu.run.run-configuration.selected-target")?;
    ui.expect_text(RUN_SELECTOR, "Selection: app (workspace)")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.run.run-configuration"),
            (
                "configuration.selected",
                "Run configuration follows the selection: app (workspace)",
            ),
        ],
    )?;
    pick(ui, RUN_SELECTOR, "Slow greeting", "Slow greeting")?;
    ui.click(RUN_SELECTOR)?;
    ui.click(&format!("{RUN_SELECTOR}.selected-target"))?;
    ui.expect_text(RUN_SELECTOR, "Selection: app (workspace)")?;
    pick(ui, BUILD_SELECTOR, "Debug", "Debug")?;

    // Stopping a test run keeps finished results and names what is missing.
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("unit:slow"))?;
    ui.expect_selected(&project_node("unit:slow"), true)?;
    ui.press("alt-f6")?;
    test_item(ui, "passed  finishes_quickly")?;
    ui.click("toolbar.projects.stop")?;
    expect_label(
        ui,
        TEST_RUN,
        "Test slow: stopped; 1 passed, 0 failed, 0 ignored",
    )?;
    test_item(
        ui,
        "tests/waits.rs (waits): 1 passed, 0 failed, 0 ignored (2 announced, 1 finished)",
    )?;
    ui.checkpoint("test-run-stopped")
}

/// Double-clicks configurations dialog item `item` and waits until item
/// `shown` reads `label`.
fn activate_configuration(ui: &mut Ui<'_>, item: &str, (shown, label): (&str, &str)) -> Outcome {
    ui.double_click(&configuration_item(item))?;
    expect_label(ui, &configuration_item(shown), label)
}

/// Double-clicks dialog item `item`, whose change must be refused with a
/// status that contains `reason`, and checks that item `kept` stays.
fn refused_configuration(ui: &mut Ui<'_>, item: &str, reason: &str, kept: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.double_click(&configuration_item(item))?;
    ui.expect_trace(mark, &[("command.failed", reason)])?;
    ui.expect_text_contains("status.message", reason)?;
    ui.expect_present(&configuration_item(kept))
}

/// Clears the text value of dialog item `item` and waits until it reads `label`.
fn clear_configuration(ui: &mut Ui<'_>, item: &str, label: &str) -> Outcome {
    ui.click(&configuration_item(item))?;
    ui.expect_selected(&configuration_item(item), true)?;
    ui.click(CONFIGURATION_INPUT)?;
    ui.expect_focused(CONFIGURATION_INPUT)?;
    ui.press("ctrl-a")?;
    ui.press("backspace")?;
    ui.press("enter")?;
    expect_label(ui, &configuration_item(item), label)
}

/// Opens the workspace fixture from the File menu and operates every kind
/// of item of the configurations dialog with the pointer and the keyboard:
/// build configurations are created, renamed, duplicated, deleted, edited
/// and made active; run configurations choose their target, directories,
/// environment and build configuration; refused changes leave the item.
fn configurations_dialog_controls(ui: &mut Ui<'_>) -> Outcome {
    ui.click("menu.file")?;
    ui.click("menu.file.open-folder")?;
    type_project(ui, "workspace", "app")?;
    edit_workspace_configurations(ui)
}

/// Opens the configurations dialog by keyboard and edits the open workspace.
pub fn edit_workspace_configurations(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_text(BUILD_SELECTOR, "Debug")?;
    let mark = ui.trace_mark()?;
    ui.press("alt-shift-f10")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "alt-shift-f10"),
            ("dialog.opened", "projects.configurations"),
        ],
    )?;
    expect_label(
        ui,
        &configuration_item("storage"),
        "[shared] values are stored in .retrowork/project.toml; [this machine] values",
    )?;
    ui.checkpoint("dialog-open")?;

    // New by activation and by a typed name, rename, duplicate and delete.
    activate_configuration(ui, "b-new", ("b/New configuration", "New configuration"))?;
    type_configuration(ui, "b-new", "Profiling", ("b/Profiling", "Profiling"))?;
    ui.click(&configuration_item("b/New configuration"))?;
    type_configuration(
        ui,
        "b/New configuration/name",
        "Checked",
        ("b/Checked", "Checked"),
    )?;
    ui.click(&configuration_item("b/Checked"))?;
    activate_configuration(
        ui,
        "b/Checked/duplicate",
        ("b/Checked copy", "Checked copy"),
    )?;
    ui.click(&configuration_item("b/Checked"))?;
    ui.click(&configuration_item("b/Checked copy"))?;
    ui.double_click(&configuration_item("b/Checked copy/delete"))?;
    ui.expect_absent(&configuration_item("b/Checked copy"))?;
    ui.checkpoint("build-configurations-managed")?;

    // Every kind of Cargo setting, and a refused unknown target triple.
    ui.click(&configuration_item("b/Profiling"))?;
    ui.click(&configuration_item("b/Profiling/set/profile"))?;
    activate_configuration(
        ui,
        "b/Profiling/set/profile/2",
        ("b/Profiling/set/profile", "Profile: profiling  [shared]"),
    )?;
    ui.click(&configuration_item("b/Profiling/set/profile"))?;
    activate_configuration(
        ui,
        "b/Profiling/set/all-features",
        ("b/Profiling/set/all-features", "[x] All features  [shared]"),
    )?;
    activate_configuration(
        ui,
        "b/Profiling/set/no-default-features",
        (
            "b/Profiling/set/no-default-features",
            "[x] No default features  [shared]",
        ),
    )?;
    let mark = ui.trace_mark()?;
    ui.click(&configuration_item("b/Profiling/set/target"))?;
    ui.click(CONFIGURATION_INPUT)?;
    ui.press("ctrl-a")?;
    ui.type_text("mips-unknown-nowhere")?;
    ui.press("enter")?;
    let refused = "build configuration `Profiling`: unknown target triple `mips-unknown-nowhere`";
    ui.expect_trace(mark, &[("command.failed", refused)])?;
    ui.expect_text_contains("status.message", refused)?;
    type_configuration(
        ui,
        "b/Profiling/set/target",
        "x86_64-unknown-linux-gnu",
        (
            "b/Profiling/set/target",
            "Target triple: x86_64-unknown-linux-gnu  [shared]",
        ),
    )?;
    type_configuration(
        ui,
        "b/Profiling/set/cargo-arguments",
        "--offline",
        (
            "b/Profiling/set/cargo-arguments",
            "Cargo arguments: --offline  [shared]",
        ),
    )?;
    type_configuration(
        ui,
        "b/Profiling/env",
        "RUST_LOG=info",
        ("b/Profiling/env", "Environment: RUST_LOG=info  [shared]"),
    )?;
    type_configuration(
        ui,
        "b/Profiling/local-env",
        "SLOW_GREETING=machine-only",
        (
            "b/Profiling/local-env",
            "Environment on this machine: SLOW_GREETING (values hidden)  [this machine]",
        ),
    )?;
    expect_value_hidden(ui, "b/Profiling/env", "machine-only")?;
    activate_configuration(ui, "b/Profiling/use", ("b/Profiling", "Profiling (active)"))?;
    ui.checkpoint("build-configuration-edited")?;
    // The triple was checked; the program below builds for the host.
    clear_configuration(
        ui,
        "b/Profiling/set/target",
        "Target triple: (none)  [shared]",
    )?;
    ui.click(&configuration_item("b/Profiling"))?;

    // A run configuration chooses its target, directories, environment and
    // the build configuration it pins.
    activate_configuration(ui, "r-new", ("r/app", "app"))?;
    ui.click(&configuration_item("r/app"))?;
    ui.click(&configuration_item("r/app/target"))?;
    let choices = configuration_item("r/app/target/");
    let slow = |row: &retrowork_workbench::semantics::UiNode| row.label == "( ) slow: bin slow";
    let snapshot = ui.wait_for("the slow binary target choice", |snapshot| {
        snapshot.with_prefix(&choices).into_iter().any(slow)
    })?;
    let slow = snapshot
        .with_prefix(&choices)
        .into_iter()
        .find(|row| slow(row))
        .expect("the condition found the slow binary");
    ui.double_click(&slow.id)?;
    expect_label(
        ui,
        &configuration_item("r/app/target"),
        "Target: slow: bin slow  [shared]",
    )?;
    ui.click(&configuration_item("r/app/target"))?;
    type_configuration(
        ui,
        "r/app/directory",
        "slow",
        ("r/app/directory", "Working directory: slow  [shared]"),
    )?;
    type_configuration(
        ui,
        "r/app/local-directory",
        "/",
        (
            "r/app/local-directory",
            "Working directory on this machine: /  [this machine]",
        ),
    )?;
    clear_configuration(
        ui,
        "r/app/local-directory",
        "Working directory on this machine: (none)  [this machine]",
    )?;
    type_configuration(
        ui,
        "r/app/env",
        "RUN_NOTE=shared",
        ("r/app/env", "Environment: RUN_NOTE=shared  [shared]"),
    )?;
    ui.click(&configuration_item("r/app/build"))?;
    activate_configuration(
        ui,
        "r/app/build/3",
        ("r/app/build", "Build configuration: Profiling  [shared]"),
    )?;
    ui.click(&configuration_item("r/app/build"))?;
    activate_configuration(ui, "r/app/use", ("r/app", "app (active)"))?;
    ui.checkpoint("run-configuration-edited")?;
    ui.click(&configuration_item("r/app"))?;
    close_configurations(ui)?;

    // The value of this machine reaches the program but is not shown, and
    // the shared file does not hold it.
    ui.press("f6")?;
    expect_build_line(ui, "tick ")?;
    ui.press("ctrl-f2")?;
    expect_task(ui, "Run bin slow: cancelled")?;
    expect_stopped_output(
        ui,
        &[
            "Configuration: Profiling (run configuration app)",
            "SLOW_GREETING=<value on this machine>",
            "cargo run -p slow --bin slow --profile=profiling",
            "greeting: machine-only",
            "directory: slow",
        ],
    )?;
    ui.checkpoint("machine-environment-reached-program")?;
    browse_files(ui, ".retrowork")?;
    reveal_project_item(ui, &file_node(".retrowork/project.toml"))?;
    ui.double_click(&file_node(".retrowork/project.toml"))?;
    ui.expect_text("doc.source", "version = 1")?;
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.wait_for("the shared file without this machine's value", |snapshot| {
        snapshot.text("doc.selection").is_some_and(|text| {
            text.contains("name = \"Profiling\"")
                && text.contains("RUN_NOTE")
                && !text.contains("machine-only")
        })
    })?;
    ui.press("alt-shift-f10")?;
    ui.expect_present(CONFIGURATIONS_CLOSE)?;

    // A build configuration that a run configuration pins stays; the
    // default makes Run follow the selected target again.
    ui.click(&configuration_item("b/Profiling"))?;
    refused_configuration(
        ui,
        "b/Profiling/delete",
        "run configuration app uses Profiling",
        "b/Profiling",
    )?;
    ui.click(&configuration_item("b/Profiling"))?;
    activate_configuration(
        ui,
        "r-default",
        ("r-default", "(x) Selected target in Projects (default)"),
    )?;
    ui.click(&configuration_item("r/app"))?;
    ui.double_click(&configuration_item("r/app/delete"))?;
    ui.expect_absent(&configuration_item("r/app"))?;

    // Deleting down to one build configuration; the last one stays.
    for name in ["Debug", "Release", "Checked"] {
        let folder = format!("b/{name}");
        ui.click(&configuration_item(&folder))?;
        ui.double_click(&configuration_item(&format!("{folder}/delete")))?;
        ui.expect_absent(&configuration_item(&folder))?;
    }
    ui.click(&configuration_item("b/Profiling"))?;
    refused_configuration(
        ui,
        "b/Profiling/delete",
        "the last build configuration cannot be deleted",
        "b/Profiling",
    )?;
    ui.checkpoint("deletion-refused")?;

    // Escape closes the dialog; the toolbar shows the active choices.
    let mark = ui.trace_mark()?;
    ui.press("escape")?;
    ui.expect_absent(CONFIGURATIONS_CLOSE)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "escape"),
            ("view.closed", "projects.configurations"),
        ],
    )?;
    ui.expect_text(BUILD_SELECTOR, "Profiling")?;
    ui.expect_text(RUN_SELECTOR, "Selection: workspace")
}

/// Keeps an unsaved edit of `main.rs` while switching and editing build
/// configurations, and checks that rust-analyzer restarts only when the
/// features it analyses with change.
fn rust_analysis_follows_build_configuration(ui: &mut Ui<'_>) -> Outcome {
    open_workspace_main(ui)?;
    ui.click(LANGUAGE_SERVERS_TAB)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "1", "0")
    })?;
    ui.click("doc.source")?;
    ui.press("ctrl-end")?;
    ui.type_text("// unsaved")?;
    ui.expect_text_contains("doc.source", "// unsaved")?;
    ui.expect_text("doc.save-state", "Modified")?;

    // Release gets a feature; Debug stays in effect, so nothing restarts.
    let mark = ui.trace_mark()?;
    ui.press("alt-shift-f10")?;
    ui.click(&configuration_item("b/Release"))?;
    ui.click(&configuration_item("b/Release/set/features"))?;
    ui.double_click(&configuration_item("b/Release/set/features/0"))?;
    expect_label(
        ui,
        &configuration_item("b/Release/set/features/0"),
        "[x] checks/fixed",
    )?;
    close_configurations(ui)?;
    ui.expect_no_trace(mark, "language-server.reconfigured")?;

    // Choosing Release by the Run menu restarts the server with its features.
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.click("menu.run.build-configuration.Release")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.run.build-configuration"),
            ("configuration.selected", "Build configuration: Release"),
            ("language-server.reconfigured", "rust-analyzer for "),
        ],
    )?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "1", "1")
    })?;
    ui.expect_text_contains("doc.source", "// unsaved")?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.checkpoint("reconfigured-for-release")?;

    // Back to Debug by the toolbar selector.
    pick(ui, BUILD_SELECTOR, "Debug", "Debug")?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "1", "2")
    })?;
    ui.expect_text_contains("doc.source", "// unsaved")?;
    ui.checkpoint("reconfigured-for-debug")
}

/// Native project policy workflow, including the Cargo check and Clippy commands.
pub const RUST_POLICY: &str = "rust-project-policy";

fn policy_item(item: &str) -> String {
    format!("view.rust.project-policy.node.{item}")
}

/// Waits for the restored fixture before exercising the settings.
pub fn wait_for_policy_fixture(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_present(PROJECTS_TAB)?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_present(&project_node("unit:rust-policy"))
    })
}

fn open_rust_policy(ui: &mut Ui<'_>) -> Outcome {
    ui.click("menu.run")?;
    choose_rust_policy(ui)
}

/// Selects the Rust project settings item in the open Run menu.
pub fn choose_rust_policy(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click("menu.run.rust-project-settings")?;
    ui.expect_trace(mark, &[("ui.activate", "menu.run.rust-project-settings")])?;
    ui.expect_present(&policy_item("project"))
}

fn close_rust_policy(ui: &mut Ui<'_>) -> Outcome {
    ui.press("escape")?;
    ui.expect_absent(&policy_item("project"))
}

fn rust_project_policy(ui: &mut Ui<'_>) -> Outcome {
    wait_for_policy_fixture(ui)?;
    ui.double_click(&project_node("target:rust-policy:lib:rust_policy"))?;
    ui.expect_text_contains("doc.source", "include!(concat!")?;
    ui.click(LANGUAGE_SERVERS_TAB)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer_at(ui, "/rust-policy", "Ready", "1", "0")
    })?;
    const BROKEN: &str = "pub const BAD: u8 = \"wrong\";";
    replace_source_text(ui, BROKEN)?;

    open_rust_policy(ui)?;
    expect_label(ui, &policy_item("build-scripts"), "Build scripts · Off")?;
    expect_label(ui, &policy_item("proc-macros"), "Procedural macros · Off")?;
    expect_label(ui, &policy_item("check-off"), "(x)")?;
    expect_label(
        ui,
        &policy_item("generated"),
        "Analysis of disabled generated code is incomplete.",
    )?;
    ui.double_click(&policy_item("build-scripts"))?;
    expect_label(
        ui,
        &policy_item("warning"),
        "Build scripts will run project code",
    )?;
    ui.checkpoint("consent")?;
    ui.double_click(&policy_item("cancel"))?;
    ui.expect_absent(&policy_item("warning"))?;
    expect_label(ui, &policy_item("build-scripts"), "Build scripts · Off")?;

    ui.double_click(&policy_item("proc-macros"))?;
    expect_label(
        ui,
        &policy_item("warning"),
        "Procedural macros require build scripts",
    )?;
    let mark = ui.trace_mark()?;
    ui.double_click(&policy_item("enable"))?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("language-server.reconfigured", "rust-analyzer"),
            ("rust.policy.changed", "proc_macros: true"),
        ],
    )?;
    expect_label(ui, &policy_item("build-scripts"), "Build scripts · On")?;
    expect_label(ui, &policy_item("proc-macros"), "Procedural macros · On")?;
    ui.expect_absent(&policy_item("generated"))?;
    ui.checkpoint("analysis-enabled")?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer_at(ui, "/rust-policy", "Ready", "1", "1")
    })?;

    let mark = ui.trace_mark()?;
    ui.double_click(&policy_item("check-cargo"))?;
    expect_label(
        ui,
        &policy_item("warning"),
        "Checking on save will run project code",
    )?;
    ui.double_click(&policy_item("enable"))?;
    expect_label(ui, &policy_item("check-cargo"), "(x)")?;
    ui.expect_trace(
        mark,
        &[
            ("rust.policy.changed", "check: Cargo"),
            ("command.executed", "language-server.restart-server"),
        ],
    )?;
    let mark = ui.trace_mark()?;
    ui.click("dialog.rust.project-policy.close")?;
    ui.expect_absent(&policy_item("project"))?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("view.closed", "rust.project-policy"),
        ],
    )?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer_at(ui, "/rust-policy", "Ready", "1", "2")
    })?;
    ui.expect_text("doc.source", BROKEN)?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.checkpoint("save-mode-restarted")?;
    ui.click("doc.source")?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-s")?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_trace(
            mark,
            &[
                ("rust.check.started", "cargo check"),
                ("rust.check.published", "cargo check"),
            ],
        )
    })?;
    ui.click(PROBLEMS_TAB)?;
    row_where(ui, PROBLEM_ROW, |cells| {
        cells.contains("mismatched types") && cells.ends_with("\tcargo check")
    })?;
    ui.expect_text_contains("doc.diagnostics", "mismatched types")?;
    ui.checkpoint("compiler-problem")?;

    open_rust_policy(ui)?;
    ui.double_click(&policy_item("check-clippy"))?;
    ui.double_click(&policy_item("enable"))?;
    expect_label(ui, &policy_item("check-clippy"), "(x)")?;
    close_rust_policy(ui)?;
    replace_source_text(
        ui,
        "pub fn nonempty(items: &[u8]) -> bool { items.len() > 0 }",
    )?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-s")?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_trace(mark, &[("rust.check.published", "cargo clippy")])
    })?;
    row_where(ui, PROBLEM_ROW, |cells| {
        cells.contains("length comparison to zero") && cells.ends_with("\tcargo clippy")
    })?;
    ui.expect_text_contains("doc.diagnostics", "length comparison to zero")?;
    ui.checkpoint("clippy-problem")?;

    open_rust_policy(ui)?;
    ui.double_click(&policy_item("check-off"))?;
    ui.double_click(&policy_item("build-scripts"))?;
    expect_label(ui, &policy_item("build-scripts"), "Build scripts · Off")?;
    expect_label(ui, &policy_item("proc-macros"), "Procedural macros · Off")?;
    expect_label(ui, &policy_item("check-off"), "(x)")?;
    ui.expect_present(&policy_item("generated"))?;
    close_rust_policy(ui)?;
    ui.wait_for("save diagnostics to clear", |snapshot| {
        !has_row(snapshot, PROBLEM_ROW, |cells| {
            cells.ends_with("\tcargo clippy")
        })
    })?;
    Ok(())
}

/// Starts the slow program, waits for its output, stops it with `stop`, and
/// checks that it really stopped.
fn run_and_stop(
    ui: &mut Ui<'_>,
    start: &mut dyn FnMut(&mut Ui<'_>) -> Outcome,
    stop: &mut dyn FnMut(&mut Ui<'_>) -> Outcome,
) -> Outcome {
    start(ui)?;
    expect_build_line(ui, "tick 2")?;
    ui.expect_text_contains(TASK_HEADER, "Run bin slow: running")?;
    let mark = ui.trace_mark()?;
    stop(ui)?;
    ui.expect_text_contains(TASK_HEADER, "Run bin slow: cancelled")?;
    ui.expect_trace(
        mark,
        &[
            ("command.executed", "projects.stop"),
            ("task.finished", "Run bin slow: cancelled"),
        ],
    )?;
    // Nothing is printed after the cancellation.
    let last_tick = |snapshot: &UiSnapshot| {
        snapshot
            .with_prefix(OUTPUT_LINE)
            .iter()
            .filter_map(|line| line.label.strip_prefix("tick ")?.parse::<u32>().ok())
            .max()
    };
    let before = last_tick(&ui.wait_for("the output", |_| true)?);
    ui.expect_no_trace(mark, "task.started")?;
    let after = last_tick(&ui.wait_for("the output", |_| true)?);
    if before != after {
        return Err(format!(
            "the program kept printing after Stop: {before:?} then {after:?}"
        ));
    }
    Ok(())
}

fn project_cancel(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-o")?;
    type_project(ui, "workspace", "app")?;
    ui.click(&project_node("target:slow:bin:slow"))?;
    ui.expect_selected(&project_node("target:slow:bin:slow"), true)?;

    run_and_stop(
        ui,
        &mut |ui| {
            ui.click("menu.run")?;
            ui.click("menu.run.run")
        },
        &mut |ui| ui.click("toolbar.projects.stop"),
    )?;
    ui.checkpoint("stopped-by-toolbar")?;
    run_and_stop(ui, &mut |ui| ui.click("toolbar.projects.run"), &mut |ui| {
        ui.press("ctrl-f2")
    })?;
    run_and_stop(ui, &mut |ui| ui.press("f6"), &mut |ui| {
        ui.click("menu.run")?;
        ui.click("menu.run.stop")
    })?;
    ui.checkpoint("stopped-by-menu")
}

/// Leaves the Projects popup open through a task completion, then opens it again.
pub fn close_running_project_reason(ui: &mut Ui<'_>) -> Outcome {
    const FIXTURE: &str = "fixtures/workspace/slow";
    const WAIT_FOR_RELEASE: &str = r#"
fn main() {
    let release = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../release-slow");
    println!("waiting for release");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
    while !release.exists() {
        assert!(std::time::Instant::now() < deadline, "release was never sent");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
"#;
    ui.change_file(
        &format!("{FIXTURE}/src/main.rs"),
        FileChange::Write(WAIT_FOR_RELEASE),
    )?;
    let slow = project_node("target:slow:bin:slow");
    let project = project_node("project");
    let close = context_item(PROJECT_MENU, "close-project");
    let explanation = format!("{close}.reason");
    ui.click(PROJECTS_TAB)?;
    ui.press("ctrl-j")?;
    ui.click(&slow)?;
    ui.press("ctrl-j")?;
    ui.press("f6")?;
    expect_build_line(ui, "waiting for release")?;
    ui.right_click(&project)?;
    const REASON: &str = "stop this project's task before closing it";
    expect_disabled_reason(ui, &close, REASON)?;
    ui.visible(&explanation)?;
    expect_label(ui, &explanation, REASON)?;
    ui.checkpoint("close-project-blocked")?;

    let mark = ui.trace_mark()?;
    ui.change_file("fixtures/release-slow", FileChange::Write("ready"))?;
    expect_task(ui, "Run bin slow: succeeded")?;
    ui.expect_trace(
        mark,
        &[
            ("task.finished", "Run bin slow: succeeded"),
            ("context_menu.closed", PROJECT_MENU),
        ],
    )?;
    ui.expect_absent(PROJECT_MENU)?;
    ui.right_click(&project)?;
    expect_enabled(ui, &close)?;
    ui.expect_absent(&explanation)?;
    ui.checkpoint("close-project-ready")?;
    ui.press("escape")?;
    ui.expect_absent(PROJECT_MENU)
}

/// The scenario called `name`.
pub fn find(name: &str) -> Option<&'static Scenario> {
    SCENARIOS.iter().find(|scenario| scenario.name == name)
}

/// Opens `auth.log` and waits until it is shown.
fn open_auth(ui: &mut Ui<'_>) -> Outcome {
    ui.click(SOURCE_AUTH)?;
    ui.expect_selected(TAB_AUTH, true)?;
    ui.expect_text("doc.summary", "12 records")
}

fn tree_selection_opens_log(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_text(
        "doc.empty",
        "No document is open. Open one from Sources, Projects or Files.",
    )?;
    ui.expect_absent(TAB_AUTH)?;
    ui.checkpoint("start")?;

    let mark = ui.trace_mark()?;
    ui.click(SOURCE_AUTH)?;
    ui.expect_selected(TAB_AUTH, true)?;
    ui.expect_selected(SOURCE_AUTH, true)?;
    ui.expect_absent("doc.empty")?;
    ui.expect_text("doc.summary", "12 records")?;
    let snapshot = ui.expect_count("doc.row.", 12)?;
    let first = snapshot.text("doc.row.0").unwrap_or_default();
    if !first.ends_with("INFO\tauth.session\tuser 42 signed in") {
        return Err(format!("unexpected first row: {first:?}"));
    }
    ui.expect_text("status.message", "Opened auth.log (12 records)")?;
    // The document appeared because of pointer input, in that order.
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("document.opened", "logs.source:auth"),
        ],
    )?;
    ui.checkpoint("auth-open")?;

    ui.click(SOURCE_KERNEL)?;
    ui.expect_selected(TAB_KERNEL, true)?;
    ui.expect_selected(TAB_AUTH, false)?;
    ui.expect_selected(SOURCE_AUTH, false)?;
    ui.expect_text("doc.summary", "8 records")?;
    ui.expect_count("doc.row.", 8)?;
    ui.checkpoint("kernel-open")
}

fn tabs_and_panels_switch(ui: &mut Ui<'_>) -> Outcome {
    open_auth(ui)?;
    ui.click(SOURCE_API)?;
    ui.expect_selected(TAB_API, true)?;
    ui.expect_text("doc.summary", "15 records")?;

    ui.click(TAB_AUTH)?;
    ui.expect_selected(TAB_AUTH, true)?;
    ui.expect_selected(TAB_API, false)?;
    ui.expect_text("doc.summary", "12 records")?;
    ui.expect_text_contains("doc.row.0", "user 42 signed in")?;

    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.expect_output_contains("Opened api.log (15 records)")?;
    ui.click(BOTTOM_STATISTICS)?;
    ui.expect_selected(BOTTOM_STATISTICS, true)?;
    ui.expect_selected(BOTTOM_OUTPUT, false)?;
    ui.expect_text("view.logstats.statistics.prop.shown", "12 of 12")?;
    ui.expect_text("view.logstats.statistics.prop.error", "3")?;
    ui.expect_absent("view.output.line.0")?;
    ui.checkpoint("statistics-panel")?;
    // The panel follows the active document.
    ui.click(TAB_API)?;
    ui.expect_text("view.logstats.statistics.prop.shown", "15 of 15")?;
    ui.click(BOTTOM_RECORD)?;
    ui.expect_present("view.logs.record.empty")?;

    // Closing a tab activates its neighbour.
    ui.click("doc.tab.logs.source:api.close")?;
    ui.expect_absent(TAB_API)?;
    ui.expect_selected(TAB_AUTH, true)?;
    ui.expect_text("doc.summary", "12 records")?;

    // Tree folders collapse and expand.
    ui.click("view.logs.sources.node.group:system")?;
    ui.expect_absent(SOURCE_KERNEL)?;
    ui.expect_text("view.logs.sources.node.group:system", "collapsed")?;
    ui.click("view.logs.sources.node.group:system")?;
    ui.expect_present(SOURCE_KERNEL)?;
    ui.checkpoint("end")
}

fn menu_by_pointer(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_absent("menu.help.list-modules")?;
    let mark = ui.trace_mark()?;
    ui.click("menu.help")?;
    ui.expect_selected("menu.help", true)?;
    ui.expect_present("menu.help.list-modules")?;
    ui.checkpoint("menu-open")?;
    ui.click("menu.help.list-modules")?;
    ui.expect_absent("menu.help.list-modules")?;
    ui.expect_selected("menu.help", false)?;
    ui.expect_output_contains("retrowork.logs 0.1.0 [bundled] active")?;
    ui.expect_output_contains("sample.workspace 0.1.0 [declarative] active")?;
    ui.expect_text_contains("status.message", "Listed ")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("ui.mouse_down", ""),
            ("command.executed", "workbench.list-modules"),
        ],
    )?;
    ui.checkpoint("modules-listed")?;

    // Escape closes an open menu without running anything.
    let mark = ui.trace_mark()?;
    ui.click("menu.file")?;
    ui.expect_present("menu.file.exit")?;
    ui.press("escape")?;
    ui.expect_absent("menu.file.exit")?;
    ui.expect_no_trace(mark, "command.executed")?;

    // An open menu covers the toolbar: a click at a toolbar button's position
    // must close the menu and must not run the button's command. This only
    // holds if clicks go through real hit testing.
    // (Reload is the leftmost button, well clear of the Help popup itself;
    // had it run, it would fail visibly because no log is open.)
    let button = ui.visible("toolbar.logs.reload")?;
    let mark = ui.trace_mark()?;
    ui.click("menu.help")?;
    ui.expect_present("menu.help.list-modules")?;
    let (x, y) = button.visible.expect("the button is visible").center();
    ui.click_at(x, y)?;
    ui.expect_absent("menu.help.list-modules")?;
    ui.expect_no_trace(mark, "command.executed")?;
    ui.expect_no_trace(mark, "command.failed")?;
    // With the menu closed the same position does reach the button.
    ui.click_at(x, y)?;
    ui.expect_trace(mark, &[("command.failed", "logs.reload")])
}

fn toolbar_and_shortcut_run_plugin_command(ui: &mut Ui<'_>) -> Outcome {
    open_auth(ui)?;
    ui.click(BOTTOM_STATISTICS)?;
    ui.expect_selected(BOTTOM_STATISTICS, true)?;

    let mark = ui.trace_mark()?;
    ui.click("toolbar.logstats.summarize")?;
    // The command brings the Output panel forward and writes to it.
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.expect_output_contains("Summary of auth.log: 12 of 12 records shown")?;
    ui.expect_output_contains("Levels: ERROR 3, WARN 2, INFO 6, DEBUG 1")?;
    ui.expect_output_contains("auth.session: 6")?;
    ui.expect_text("status.message", "Summarized 12 records of auth.log")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("command.executed", "logstats.summarize"),
        ],
    )?;
    ui.checkpoint("summary-by-toolbar")?;

    // Keyboard: clear the Output, then summarize again with the shortcut.
    let mark = ui.trace_mark()?;
    ui.press("ctrl-l")?;
    ui.expect_present("view.output.empty")?;
    ui.expect_text("status.message", "Output cleared")?;
    ui.press("ctrl-shift-m")?;
    ui.expect_output_contains("Summary of auth.log: 12 of 12 records shown")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "ctrl-l"),
            ("command.executed", "output.clear"),
            ("ui.key_down", "ctrl-shift-m"),
            ("command.executed", "logstats.summarize"),
        ],
    )?;
    ui.checkpoint("summary-by-shortcut")
}

fn filter_by_keyboard(ui: &mut Ui<'_>) -> Outcome {
    open_auth(ui)?;
    ui.click(BOTTOM_STATISTICS)?;

    ui.press("ctrl-f")?;
    ui.expect_focused("doc.filter")?;
    ui.type_text("level:error")?;
    ui.expect_text("doc.filter", "level:error")?;
    ui.expect_text("doc.summary", "3 of 12 records")?;
    let snapshot = ui.expect_count("doc.row.", 3)?;
    for row in snapshot.with_prefix("doc.row.") {
        let cells = row.value.as_deref().unwrap_or_default();
        if !cells.contains("\tERROR\t") {
            return Err(format!("row {} is not an error: {cells:?}", row.id));
        }
    }
    // Another plugin's view sees the same filtered records.
    ui.expect_text("view.logstats.statistics.prop.shown", "3 of 12")?;
    ui.checkpoint("errors-only")?;

    // Typing continues where the caret is.
    ui.type_text(" db")?;
    ui.expect_text("doc.filter", "level:error db")?;
    ui.expect_text("doc.summary", "2 of 12 records")?;
    ui.expect_count("doc.row.", 2)?;

    // Backspace edits the field like any text field.
    ui.press("backspace")?;
    ui.press("backspace")?;
    ui.press("backspace")?;
    ui.expect_text("doc.filter", "level:error")?;
    ui.expect_text("doc.summary", "3 of 12 records")?;

    // A shortcut clears the filter while the field has focus.
    ui.press("ctrl-alt-f")?;
    ui.expect_text("doc.filter", "")?;
    ui.expect_text("doc.summary", "12 records")?;
    ui.expect_count("doc.row.", 12)?;

    // A malformed query shows nothing and says why.
    ui.press("ctrl-f")?;
    ui.type_text("level:eror")?;
    ui.expect_text_contains("doc.summary", "Filter problem: unknown level `eror`")?;
    ui.expect_count("doc.row.", 0)?;
    ui.expect_present("doc.empty")?;
    ui.checkpoint("filter-problem")
}

fn declarative_package_contributions(ui: &mut Ui<'_>) -> Outcome {
    ui.click(SOURCE_API)?;
    ui.expect_text("doc.summary", "15 records")?;

    let mark = ui.trace_mark()?;
    ui.click("menu.filters")?;
    ui.expect_present("menu.filters.errors-only")?;
    ui.checkpoint("filters-menu")?;
    ui.click("menu.filters.errors-only")?;
    ui.expect_text("doc.filter", "level:error")?;
    ui.expect_text("doc.summary", "2 of 15 records")?;
    ui.expect_count("doc.row.", 2)?;
    ui.expect_trace(mark, &[("command.executed", "logs.filter.set")])?;

    ui.press("ctrl-2")?;
    ui.expect_text("doc.filter", "level:warn level:error")?;
    ui.expect_text("doc.summary", "4 of 15 records")?;
    ui.press("ctrl-1")?;
    ui.expect_text("doc.summary", "2 of 15 records")?;
    ui.checkpoint("end")
}

fn record_detail(ui: &mut Ui<'_>) -> Outcome {
    open_auth(ui)?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.click("doc.row.4")?;
    ui.expect_selected("doc.row.4", true)?;
    ui.expect_selected(BOTTOM_RECORD, true)?;
    ui.expect_text("view.logs.record.prop.level", "ERROR")?;
    ui.expect_text("view.logs.record.prop.component", "auth.db")?;
    ui.expect_text(
        "view.logs.record.prop.message",
        "connection refused (attempt 1)",
    )?;
    ui.checkpoint("row-selected")?;

    ui.click("doc.row.0")?;
    ui.expect_selected("doc.row.4", false)?;
    ui.expect_text("view.logs.record.prop.message", "user 42 signed in")?;

    // A selection that the filter removes is dropped, not left dangling.
    ui.press("ctrl-1")?;
    ui.expect_text("doc.summary", "3 of 12 records")?;
    ui.expect_present("view.logs.record.empty")
}

fn command_error_is_visible(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-shift-m")?;
    let message =
        "Command `logstats.summarize` failed: no log is open; select one in Sources first";
    ui.expect_text("status.message", message)?;
    ui.expect_output_contains(message)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "ctrl-shift-m"),
            ("command.failed", "logstats.summarize"),
        ],
    )?;
    ui.checkpoint("error-shown")
}

/// Clicks item `item` of menu `menu`.
fn choose(ui: &mut Ui<'_>, menu: &str, item: &str) -> Outcome {
    ui.click(&format!("menu.{menu}"))?;
    ui.click(&format!("menu.{menu}.{item}"))?;
    ui.expect_absent(&format!("menu.{menu}.{item}"))
}

/// Covers the contributed controls the workflow scenarios above do not
/// touch. The end-to-end runner fails when a control is operated by no
/// scenario, so a new menu item, button, shortcut or panel needs a line here
/// or in a workflow scenario, with an assertion on what it visibly does.
fn contributed_controls_reach_their_commands(ui: &mut Ui<'_>) -> Outcome {
    ui.click("dock.left.tab.logs.sources")?;
    ui.expect_selected("dock.left.tab.logs.sources", true)?;
    open_auth(ui)?;

    // View > Focus Filter, then the three ways to change or clear a filter.
    choose(ui, "view", "focus-filter")?;
    ui.expect_focused("doc.filter")?;
    ui.type_text("token")?;
    ui.expect_text("doc.summary", "3 of 12 records")?;
    choose(ui, "filters", "clear")?;
    ui.expect_text("doc.filter", "")?;
    ui.expect_text("doc.summary", "12 records")?;
    choose(ui, "filters", "warnings-and-errors")?;
    ui.expect_text("doc.filter", "level:warn level:error")?;
    ui.expect_text("doc.summary", "5 of 12 records")?;
    ui.click("toolbar.logs.clear-filter")?;
    ui.expect_text("doc.filter", "")?;
    ui.expect_text("doc.summary", "12 records")?;

    // Reload from the menu and with F5; each reports in the Output.
    choose(ui, "view", "clear-output")?;
    ui.expect_present("view.output.empty")?;
    choose(ui, "view", "reload-log")?;
    ui.expect_text("status.message", "Reloaded auth.log (12 records)")?;
    ui.expect_count("view.output.line.", 1)?;
    ui.press("f5")?;
    ui.expect_count("view.output.line.", 2)?;
    ui.expect_text("view.output.line.1", "Reloaded auth.log (12 records)")?;

    // Tools > Summarize Levels is the menu route to the plugin command.
    choose(ui, "tools", "summarize-levels")?;
    ui.expect_output_contains("Summary of auth.log: 12 of 12 records shown")?;

    // Three ways to bring the Output panel forward.
    ui.click(BOTTOM_STATISTICS)?;
    ui.expect_selected(BOTTOM_OUTPUT, false)?;
    choose(ui, "view", "output")?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.click(BOTTOM_RECORD)?;
    ui.expect_selected(BOTTOM_OUTPUT, false)?;
    ui.press("ctrl-4")?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.click(BOTTOM_STATISTICS)?;
    ui.click(BOTTOM_OUTPUT)?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.expect_selected(BOTTOM_STATISTICS, false)?;

    // Two ways to close the active document.
    ui.click(SOURCE_API)?;
    ui.expect_selected(TAB_API, true)?;
    ui.press("ctrl-w")?;
    ui.expect_absent(TAB_API)?;
    ui.expect_selected(TAB_AUTH, true)?;
    ui.expect_text("status.message", "Closed api.log")?;
    choose(ui, "file", "close-document")?;
    ui.expect_absent(TAB_AUTH)?;
    ui.expect_present("doc.empty")?;
    ui.checkpoint("end")
}

/// The edge between the left dock and the documents, as a point to press on.
fn left_divider(dock: &Rect) -> (f32, f32) {
    (dock.x + dock.width, dock.y + dock.height / 2.)
}

/// The edge between the documents and the bottom dock, as a point to press on.
fn bottom_divider(dock: &Rect) -> (f32, f32) {
    (dock.x + dock.width / 2., dock.y)
}

/// Brings the last tab of the dock `location` (`left` or `bottom`) into
/// view with the mouse wheel over its row of tabs, and selects it with the
/// pointer. Returns whether the tab lay partly or wholly outside the dock
/// before the wheel turned.
fn reach_last_tab(ui: &mut Ui<'_>, location: &str) -> Outcome<bool> {
    let prefix = format!("dock.{location}.tab.");
    let snapshot = ui.wait_for("the tabs of the dock", |snapshot| {
        !snapshot.with_prefix(&prefix).is_empty()
    })?;
    let last = snapshot
        .with_prefix(&prefix)
        .last()
        .map(|tab| tab.id.clone());
    let last = last.expect("the condition checked for tabs");
    reach_dock_tab(ui, location, &last)
}

fn reach_dock_tab(ui: &mut Ui<'_>, location: &str, tab: &str) -> Outcome<bool> {
    let dock = ui.visible(&format!("dock.{location}"))?.bounds;
    let drawn = ui.wait_for(&format!("`{tab}` to be drawn"), |snapshot| {
        snapshot.find(tab).is_some()
    })?;
    let mut node = drawn
        .find(tab)
        .expect("the condition found the tab")
        .clone();
    let fits = |node: &retrowork_workbench::semantics::UiNode| {
        node.visible
            .is_some_and(|seen| seen.width >= node.bounds.width - 0.5)
    };
    let clipped = !fits(&node);
    let strip = (dock.x + dock.width / 2., dock.y + 12.);
    let direction = if node.bounds.x < dock.x { -1 } else { 1 };
    while !fits(&node) {
        if node.bounds.width > dock.width {
            return Err(format!("`{tab}` is wider than the dock"));
        }
        let previous = node.bounds.x;
        ui.scroll_at(strip, direction * 3)?;
        let moved = ui.wait_for(&format!("`{tab}` to scroll into the dock"), |snapshot| {
            snapshot.find(tab).is_some_and(|node| {
                fits(node) || (node.bounds.x - previous) * (direction as f32) < -0.5
            })
        })?;
        node = moved
            .find(tab)
            .expect("the condition found the tab")
            .clone();
    }
    ui.click(tab)?;
    ui.expect_selected(tab, true)?;
    Ok(clipped)
}

/// Resizes both docks with the pointer, hides, shows and resets them with
/// View menu items and shortcuts, and reads every size from the snapshot.
pub fn dock_layout_controls(ui: &mut Ui<'_>) -> Outcome {
    let (width, height) = ui.window_size()?;
    let default = DockLayout::default();
    let (least_left, most_left) = DockLayout::limits(ViewLocation::Left, width);
    let dock_height = ui.visible("dock.area")?.bounds.height;
    let (least_bottom, most_bottom) = DockLayout::limits(ViewLocation::Bottom, dock_height);

    let left = ui.expect_extent("dock.left", false, default.left.size)?;
    let bottom = ui.expect_extent("dock.bottom", true, default.bottom.size)?;
    ui.checkpoint("docks-at-default-size")?;

    // Dragging a divider moves it with the pointer.
    let mark = ui.trace_mark()?;
    let (x, y) = left_divider(&left);
    ui.drag((x, y), (x + 120., y))?;
    let left = ui.expect_extent("dock.left", false, default.left.size + 120.)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("ui.activate", "dock.left.divider"),
            ("layout.changed", "left"),
        ],
    )?;
    let (x, y) = bottom_divider(&bottom);
    ui.drag((x, y), (x, y - 100.))?;
    let bottom = ui.expect_extent("dock.bottom", true, default.bottom.size + 100.)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "dock.bottom.divider"),
            ("layout.changed", "bottom"),
        ],
    )?;
    ui.checkpoint("docks-resized")?;

    // Far past either end, a dock stops at its limit.
    let (x, y) = left_divider(&left);
    ui.drag((x, y), (width - 5., y))?;
    let left = ui.expect_extent("dock.left", false, most_left)?;
    // A wide left dock leaves the bottom tabs little room; the last one is
    // still reachable by scrolling their row.
    if !reach_last_tab(ui, "bottom")? {
        return Err("the bottom dock's last tab fits beside a left dock at its limit".into());
    }
    ui.checkpoint("last-bottom-tab-reached")?;
    let (x, y) = left_divider(&left);
    ui.drag((x, y), (2., y))?;
    ui.expect_extent("dock.left", false, least_left)?;
    reach_last_tab(ui, "left")?;
    let (x, y) = bottom_divider(&bottom);
    ui.drag((x, y), (x, 1.))?;
    let bottom = ui.expect_extent("dock.bottom", true, most_bottom)?;
    let (x, y) = bottom_divider(&bottom);
    ui.drag((x, y), (x, height - 1.))?;
    ui.expect_extent("dock.bottom", true, least_bottom)?;
    ui.checkpoint("docks-at-their-limits")?;

    // The View menu hides and shows each dock; the size comes back.
    let mark = ui.trace_mark()?;
    choose(ui, "view", "toggle-left-dock")?;
    ui.expect_absent("dock.left")?;
    ui.expect_absent("dock.left.tab.logs.sources")?;
    ui.expect_text("status.message", "Left Dock hidden")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.view.toggle-left-dock"),
            ("layout.changed", "left 140 hidden"),
        ],
    )?;
    ui.checkpoint("left-dock-hidden")?;
    choose(ui, "view", "toggle-left-dock")?;
    ui.expect_extent("dock.left", false, least_left)?;
    ui.expect_text("status.message", "Left Dock shown")?;
    choose(ui, "view", "toggle-bottom-dock")?;
    ui.expect_absent("dock.bottom")?;
    ui.expect_text("status.message", "Bottom Dock hidden")?;
    choose(ui, "view", "toggle-bottom-dock")?;
    ui.expect_extent("dock.bottom", true, least_bottom)?;

    // The same with shortcuts.
    let mark = ui.trace_mark()?;
    ui.press("ctrl-b")?;
    ui.expect_absent("dock.left")?;
    ui.press("ctrl-j")?;
    ui.expect_absent("dock.bottom")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "ctrl-b"),
            ("ui.activate", "key.ctrl-b"),
            ("ui.key_down", "ctrl-j"),
            ("ui.activate", "key.ctrl-j"),
        ],
    )?;
    ui.checkpoint("both-docks-hidden")?;
    // Showing a view of a hidden dock shows the dock.
    ui.press("ctrl-4")?;
    ui.expect_extent("dock.bottom", true, least_bottom)?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.press("ctrl-b")?;
    ui.expect_extent("dock.left", false, least_left)?;

    // Reset Layout restores the default sizes and shows both docks.
    choose(ui, "view", "reset-layout")?;
    ui.expect_extent("dock.left", false, default.left.size)?;
    ui.expect_extent("dock.bottom", true, default.bottom.size)?;
    ui.expect_text("status.message", "Layout reset")?;
    let left = ui.visible("dock.left")?.bounds;
    let (x, y) = left_divider(&left);
    ui.drag((x, y), (x + 60., y))?;
    ui.expect_extent("dock.left", false, default.left.size + 60.)?;
    ui.press("ctrl-j")?;
    ui.expect_absent("dock.bottom")?;
    ui.press("ctrl-0")?;
    ui.expect_extent("dock.left", false, default.left.size)?;
    ui.expect_extent("dock.bottom", true, default.bottom.size)?;
    ui.expect_trace(
        mark,
        &[("ui.key_down", "ctrl-0"), ("ui.activate", "key.ctrl-0")],
    )?;
    ui.checkpoint("layout-reset")
}

/// How far [`arrange_docks`] drags each divider.
const ARRANGED_LEFT_GAIN: f32 = 90.;
const ARRANGED_BOTTOM_GAIN: f32 = 60.;
const ARRANGED_LOWER_GAIN: f32 = 40.;
const ARRANGED_RIGHT_GAIN: f32 = 30.;

/// Leaves the docks the way [`expect_arranged_docks`] looks for after a
/// restart: every dock made larger with the pointer, Problems in the right dock,
/// Projects in front on the left, and then Outline and the left dock hidden.
pub fn arrange_docks(ui: &mut Ui<'_>) -> Outcome {
    let default = DockLayout::default();
    ui.click(PROJECTS_TAB)?;
    ui.expect_selected(PROJECTS_TAB, true)?;
    let left = ui.visible("dock.left")?.bounds;
    let (x, y) = left_divider(&left);
    ui.drag((x, y), (x + ARRANGED_LEFT_GAIN, y))?;
    ui.expect_extent("dock.left", false, default.left.size + ARRANGED_LEFT_GAIN)?;
    let bottom = ui.visible("dock.bottom")?.bounds;
    let (x, y) = bottom_divider(&bottom);
    ui.drag((x, y), (x, y - ARRANGED_BOTTOM_GAIN))?;
    ui.expect_extent(
        "dock.bottom",
        true,
        default.bottom.size + ARRANGED_BOTTOM_GAIN,
    )?;
    panes::choose_right_pane(ui, "projects.problems")?;
    let right = ui.visible("dock.right")?.bounds;
    let (x, y) = (right.x, right.y + right.height / 2.);
    ui.drag((x, y), (x - ARRANGED_RIGHT_GAIN, y))?;
    ui.expect_extent(
        "dock.right",
        false,
        default.right_width + ARRANGED_RIGHT_GAIN,
    )?;
    let lower = ui.visible("dock.left-lower")?.bounds;
    let (x, y) = bottom_divider(&lower);
    ui.drag((x, y), (x, y - ARRANGED_LOWER_GAIN))?;
    ui.expect_extent(
        "dock.left-lower",
        true,
        default.left_lower.size + ARRANGED_LOWER_GAIN,
    )?;
    toggle_outline_by_shortcut(ui, false)?;
    ui.press("ctrl-b")?;
    ui.expect_absent("dock.left")
}

/// Checks the layout [`arrange_docks`] left behind: the pane on the right, the
/// sizes, the hidden left panes and the view in front.
pub fn expect_arranged_docks(ui: &mut Ui<'_>) -> Outcome {
    let default = DockLayout::default();
    ui.expect_absent("dock.left")?;
    ui.expect_extent(
        "dock.bottom",
        true,
        default.bottom.size + ARRANGED_BOTTOM_GAIN,
    )?;
    ui.expect_extent(
        "dock.right",
        false,
        default.right_width + ARRANGED_RIGHT_GAIN,
    )?;
    let problems = panes::dock_tab(ViewLocation::Right, "projects.problems");
    ui.click(&problems)?;
    ui.expect_selected(&problems, true)?;
    ui.expect_absent(PROBLEMS_TAB)?;
    ui.press("ctrl-b")?;
    ui.expect_extent("dock.left", false, default.left.size + ARRANGED_LEFT_GAIN)?;
    ui.expect_selected(PROJECTS_TAB, true)?;
    ui.expect_absent("dock.left-lower")?;
    toggle_outline_by_shortcut(ui, true)?;
    ui.expect_extent(
        "dock.left-lower",
        true,
        default.left_lower.size + ARRANGED_LOWER_GAIN,
    )?;
    ui.expect_selected(PROJECTS_TAB, true)
}

fn process_plugin_action(ui: &mut Ui<'_>) -> Outcome {
    run_process_sample(ui)?;
    ui.checkpoint("plugin-output")
}

/// Opens a sample log and verifies the process package's visible result.
pub fn run_process_sample(ui: &mut Ui<'_>) -> Outcome {
    open_auth(ui)?;
    ui.press("ctrl-1")?;
    ui.expect_text("doc.summary", "3 of 12 records")?;

    let mark = ui.trace_mark()?;
    ui.click("menu.tools")?;
    ui.click("menu.tools.top-components")?;
    // The plugin sees what the user sees: the filtered records.
    ui.expect_output_contains("Top components in auth.log (3 records shown):")?;
    ui.expect_output_contains("2  auth.db")?;
    ui.expect_output_contains("1  auth.session")?;
    ui.expect_text("status.message", "Top components: 2 found")?;
    ui.expect_trace(
        mark,
        &[
            ("plugin.invoked", "sample.top-components"),
            ("plugin.completed", "sample.top-components"),
        ],
    )
}

/// Opens About from the Help menu and waits for the build details to render.
pub fn open_about_dialog(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click("menu.help.about")?;
    ui.expect_present("dialog.retrowork.about.close")?;
    ui.expect_trace(mark, &[("dialog.opened", "retrowork.about")])
}

/// Exercises the installed workbench and the separately located sample packages.
fn installed_application(ui: &mut Ui<'_>) -> Outcome {
    const CLOSE: &str = "dialog.retrowork.about.close";
    ui.click("menu.help")?;
    open_about_dialog(ui)?;
    let version: String = serde_json::from_str(&ui.read_file("installed-version.json")?)
        .map_err(|error| format!("read installed CLI version: {error}"))?;
    for (index, line) in version.lines().enumerate() {
        let id = format!("view.retrowork.about.line.{index}");
        ui.expect_text(&id, line)?;
    }
    ui.checkpoint("about-build")?;
    ui.click(CLOSE)?;
    ui.expect_absent(CLOSE)?;
    ui.click("menu.help")?;
    open_about_dialog(ui)?;
    ui.press("escape")?;
    ui.expect_absent(CLOSE)?;
    process_plugin_action(ui)
}

/// Exercises target selection with local dependencies and a build script.
fn project_workspace_dependencies(ui: &mut Ui<'_>) -> Outcome {
    ui.click("menu.file")?;
    ui.click("menu.file.open-folder")?;
    type_project(ui, "dependencies", "support")?;
    ui.click("toolbar.projects.build")?;
    expect_task(ui, "Build dependencies: succeeded")?;
    ui.click(&project_node("target:workspace-app:bin:workspace-app"))?;
    ui.press("f6")?;
    expect_task(ui, "Run bin workspace-app: succeeded")?;
    expect_build_line(ui, "local dependency ready")?;
    ui.checkpoint("workspace-built-and-ran")?;
    ui.click(&project_node("target:workspace-app:example:greeting"))?;
    ui.press("f6")?;
    expect_task(ui, "Run example greeting: succeeded")?;
    expect_build_line(ui, "example local dependency")?;
    ui.checkpoint("example-ran")
}

/// Opens the sample counter by bringing its bottom dock tab into view.
pub fn open_native_sample(ui: &mut Ui<'_>) -> Outcome {
    reach_dock_tab(ui, "bottom", "dock.bottom.tab.sample.counter")?;
    ui.expect_text("view.sample.counter.value", "Count: 0")
}

/// Tests an independently rendered plugin control with pointer and keyboard input.
fn native_plugin_view(ui: &mut Ui<'_>) -> Outcome {
    open_native_sample(ui)?;
    ui.click("view.sample.counter.increment")?;
    ui.expect_text("view.sample.counter.value", "Count: 1")?;
    ui.expect_focused("view.sample.counter.increment")?;
    ui.press("enter")?;
    ui.expect_text("view.sample.counter.value", "Count: 2")?;
    ui.press("space")?;
    ui.expect_text("view.sample.counter.value", "Count: 3")?;
    ui.checkpoint("custom-control-updated")
}

/// Confirms availability changes with project selection and gates shortcuts.
fn project_command_availability(ui: &mut Ui<'_>) -> Outcome {
    ui.wait_for("Build unavailable without a project", |snapshot| {
        snapshot
            .find("toolbar.projects.build")
            .is_some_and(|node| node.disabled_reason.is_some())
    })?;
    ui.press("f11")?;
    ui.expect_text_contains("status.message", "no project is open")?;
    ui.click("menu.file")?;
    ui.click("menu.file.open-folder")?;
    type_project(ui, "dependencies", "support")?;
    ui.click(&project_node("target:support:lib:support"))?;
    ui.wait_for("Run unavailable for a library", |snapshot| {
        snapshot.find("toolbar.projects.run").is_some_and(|node| {
            node.disabled_reason
                .as_ref()
                .is_some_and(|reason| reason.contains("cannot be run"))
        })
    })?;
    ui.press("f6")?;
    ui.expect_text_contains("status.message", "cannot be run")?;
    ui.click(&project_node("target:workspace-app:bin:workspace-app"))?;
    ui.wait_for("Run available for a binary", |snapshot| {
        snapshot
            .find("toolbar.projects.run")
            .is_some_and(|node| node.disabled_reason.is_none())
    })?;
    ui.checkpoint("availability-follows-selection")
}

/// Exercises common and custom project actions without knowing the provider's process details.
fn ninja_project_actions(ui: &mut Ui<'_>) -> Outcome {
    ui.click("menu.file")?;
    ui.click("menu.file.open-folder")?;
    type_project(ui, "ninja", "build")?;
    ui.click("toolbar.projects.build")?;
    expect_task(ui, "Build ninja: succeeded")?;
    ui.press("f6")?;
    expect_task(ui, "Run ninja: succeeded")?;
    expect_build_line(ui, "Hello from Ninja")?;
    ui.press("alt-f6")?;
    // Ninja reports no single tests, and Test Results says so.
    expect_label(
        ui,
        TEST_RUN,
        "Test ninja: succeeded; 0 passed, 0 failed, 0 ignored; no test results were recognized, see Build Output",
    )?;
    ui.click(BUILD_OUTPUT_TAB)?;
    expect_task(ui, "Test ninja: succeeded")?;
    expect_build_line(ui, "Ninja tests passed")?;
    ui.click("menu.run")?;
    ui.click("menu.run.ninja.clean")?;
    expect_task(ui, "Clean Ninja Outputs ninja: succeeded")?;
    ui.checkpoint("custom-action-completed")
}

/// Opens an existing Cargo checkout from the native directory picker.
pub const OPEN_CARGO_CHECKOUT: &str = "open-cargo-checkout";
/// Drops the Open Folder shortcut before the directory picker opens.
pub const DROPPED_OPEN_CARGO_CHECKOUT: &str = "dropped-shortcut-opening-cargo-checkout";

/// Requests the real Open Folder picker and waits for the shortcut to arrive.
pub fn request_open_folder(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-o")?;
    ui.expect_trace(mark, &[("dialog.opened", "folder")])
}

fn open_cargo_checkout(ui: &mut Ui<'_>) -> Outcome {
    const WORKSPACE: &str = "fixtures/workspace";
    const CONFIGURED: &str = "fixtures/dependencies";
    const BROKEN: &str = "fixtures/debug-tests";
    const MANIFEST: &str = "fixtures/debug-tests/Cargo.toml";
    const OPEN_MANIFEST: &str = "fixtures/workspace/Cargo.toml";
    const UNFINISHED: &str = "[workspace\n";
    for directory in [WORKSPACE, BROKEN] {
        ui.change_file(
            &format!("{directory}/.retrowork"),
            FileChange::Rename(&format!("{directory}/fixture-configuration")),
        )?;
    }
    let configuration = format!("{CONFIGURED}/.retrowork/project.toml");
    let config = ui
        .read_file(&configuration)?
        .replace("name = \"dependencies\"", "name = \"Team Dependencies\"");
    ui.change_file(&configuration, FileChange::Write(&config))?;

    let mark = ui.trace_mark()?;
    ui.click("menu.file")?;
    ui.click("menu.file.open-folder")?;
    ui.choose_folder(None)?;
    ui.expect_trace(
        mark,
        &[("dialog.opened", "folder"), ("dialog.closed", "folder")],
    )?;
    ui.expect_no_trace(mark, "project.discovering")?;
    ui.expect_absent(&project_node("project"))?;
    ui.checkpoint("picker-cancelled")?;

    request_open_folder(ui)?;
    type_project(ui, "workspace", "greeter")?;
    let member = project_node("unit:greeter");
    reveal_project_item(ui, &member)?;
    ui.click(&member)?;
    ui.expect_selected(&member, true)?;
    ui.expect_text(&member, "collapsed")?;
    ui.click(&member)?;
    ui.expect_text(&member, "expanded")?;
    let target = project_node("target:greeter:lib:greeter");
    reveal_project_item(ui, &target)?;
    ui.double_click(&target)?;
    ui.expect_text_contains("doc.source", "pub fn greeting")?;
    let (tab, _) = selected_document(ui, "projects.source")?;
    if !tab.ends_with("/workspace/greeter/src/lib.rs") {
        return Err(format!(
            "Projects opened {tab} instead of greeter/src/lib.rs"
        ));
    }
    expect_missing_file(ui, &format!("{WORKSPACE}/.retrowork/project.toml"))?;
    ui.checkpoint("member-source")?;

    open_project(ui, "dependencies", "Team Dependencies")?;
    expect_label(
        ui,
        "view.projects.tree.node.p2/project",
        "Team Dependencies (Cargo)",
    )?;
    ui.expect_file(&configuration, &config)?;
    ui.checkpoint("configured-project")?;

    // Opening an open project again only focuses it, so an unfinished
    // manifest does not stand in the way.
    let manifest = ui.read_file(OPEN_MANIFEST)?;
    let mark = ui.trace_mark()?;
    ui.change_file(OPEN_MANIFEST, FileChange::Write(UNFINISHED))?;
    reach_dock_tab(ui, "bottom", HEALTH_TAB)?;
    ui.click(HEALTH_TAB)?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        health_entry(ui, "Reload", "cargo metadata failed").map(drop)
    })?;
    request_open_folder(ui)?;
    choose_directory(ui, WORKSPACE)?;
    ui.expect_text("status.message", "Project is already open")?;
    ui.expect_selected(&target, true)?;
    ui.expect_absent("view.projects.tree.node.p3/project")?;
    ui.expect_no_trace(mark, "project.failed")?;
    ui.expect_file(OPEN_MANIFEST, UNFINISHED)?;
    expect_missing_file(ui, &format!("{WORKSPACE}/.retrowork/project.toml"))?;
    ui.checkpoint("focused-with-broken-manifest")?;
    ui.change_file(OPEN_MANIFEST, FileChange::Write(&manifest))?;

    let saved_metadata = format!("{WORKSPACE}/fixture-configuration");
    let saved_config = format!("{saved_metadata}/project.toml");
    let shared_name = ui
        .read_file(&saved_config)?
        .replace("name = \"workspace\"", "name = \"Team Workspace\"");
    ui.change_file(&saved_config, FileChange::Write(&shared_name))?;
    ui.change_file(
        &saved_metadata,
        FileChange::Rename(&format!("{WORKSPACE}/.retrowork")),
    )?;
    request_open_folder(ui)?;
    choose_directory(ui, WORKSPACE)?;
    expect_label(ui, &project_node("project"), "Team Workspace (Cargo)")?;
    ui.expect_selected(&target, true)?;
    ui.expect_absent("view.projects.tree.node.p3/project")?;
    ui.checkpoint("reopened-with-shared-name")?;
    reach_dock_tab(ui, "bottom", BOTTOM_OUTPUT)?;
    open_folder::return_to_invalid_configuration(ui, WORKSPACE, &target)?;

    let manifest = ui.read_file(MANIFEST)?;
    ui.change_file(MANIFEST, FileChange::Write(UNFINISHED))?;
    request_open_folder(ui)?;
    choose_directory(ui, BROKEN)?;
    ui.expect_text_contains("status.message", "cargo metadata failed")?;
    let failure = ui
        .expect_count("view.projects.tree.node.discovery-", 1)?
        .with_prefix("view.projects.tree.node.discovery-")[0]
        .id
        .clone();
    expect_missing_file(ui, &format!("{BROKEN}/.retrowork/project.toml"))?;
    reveal_project_item(ui, &failure)?;
    ui.double_click(&failure)?;
    let discovery = health_entry(ui, "Discovery", "cargo metadata failed")?;
    let retry = format!("{discovery}/action");
    expect_label(ui, &retry, "↻ Retry Discovery")?;
    ui.click(&tab)?;
    let source = ui
        .visible("doc.source")?
        .value
        .ok_or("the editor did not report its text")?;
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.type_text("!")?;
    ui.expect_text("doc.source", &format!("!{source}"))?;
    ui.press("ctrl-z")?;
    ui.expect_text("doc.source", &source)?;
    ui.checkpoint("failed-discovery-with-editor")?;

    ui.expect_file(MANIFEST, UNFINISHED)?;
    ui.change_file(MANIFEST, FileChange::Write(&manifest))?;
    ui.double_click(&retry)?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_text_contains("status.message", "Opened debug-tests")
    })?;
    ui.expect_absent(&discovery)?;
    ui.expect_absent(&failure)?;
    ui.expect_selected(&tab, true)?;
    ui.checkpoint("discovery-retried")
}

/// Exercises project membership entirely through visible controls.
fn multiple_project_roots(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-o")?;
    choose_directory(ui, "fixtures/import-folder")?;
    ui.expect_text_contains("status.message", "Opened import-folder")?;
    ui.expect_present(&project_node("group:Sources"))?;
    ui.click(&project_node("file:src"))?;
    let example = project_node("file:src/example.txt");
    ui.double_click(&example)?;
    ui.expect_text("doc.source", "A read-only document.")?;
    ui.right_click(&example)?;
    choose_context(ui, PROJECT_MENU, "rename-file", "projects.rename-file")?;
    ui.click("dialog.rename-file.cancel")?;
    ui.expect_absent(RENAME_CONFIRM)?;
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.type_text("unexpected")?;
    ui.expect_text_contains("doc.source", "unexpected")?;
    ui.press("ctrl-z")?;
    ui.expect_text("doc.source", "A read-only document.")?;
    ui.press("shift-end")?;
    ui.expect_text("doc.selection", "A read-only document.")?;
    ui.press("ctrl-c")?;
    ui.checkpoint("source-selection")?;
    ui.click("dock.left.tab.logs.sources")?;
    ui.click(SOURCE_AUTH)?;
    ui.click("doc.filter")?;
    ui.press("ctrl-a")?;
    ui.press("ctrl-v")?;
    ui.expect_text("doc.filter", "A read-only document.")?;
    ui.click(PROJECTS_TAB)?;
    ui.click("menu.file")?;
    ui.click("menu.file.close-project")?;
    ui.expect_absent(&project_node("project"))?;
    ui.press("ctrl-o")?;
    choose_directory(ui, "fixtures/import-folder")?;
    ui.expect_present("view.projects.tree.node.p2/project")?;
    ui.click("view.projects.tree.node.p2/project")?;
    ui.press("ctrl-o")?;
    choose_directory(ui, "fixtures/ninja")?;
    ui.expect_present("view.projects.tree.node.p3/project")?;
    ui.expect_present("view.projects.tree.node.p2/project")?;
    ui.click("view.projects.tree.node.p2/project")?;
    ui.expect_selected("view.projects.tree.node.p2/project", true)?;
    ui.press("f11")?;
    ui.expect_text_contains("status.message", "no build-tool provider")?;
    ui.checkpoint("multiple-projects")?;
    ui.click("menu.file")?;
    ui.click("menu.file.close-project")?;
    ui.expect_absent("view.projects.tree.node.p2/project")?;
    ui.expect_present("view.projects.tree.node.p3/project")
}

/// Browses to a directory and confirms the dialog's current operation.
fn choose_directory(ui: &mut Ui<'_>, directory: &str) -> Outcome {
    ui.choose_folder(Some(directory))
}

fn enter_cargo_name(ui: &mut Ui<'_>, menu: &str, item: &str, name: &str) -> Outcome {
    ui.click(&format!("menu.{menu}"))?;
    ui.click(&format!("menu.{menu}.{item}"))?;
    ui.click(CARGO_CREATION_NAME)?;
    ui.type_text(name)?;
    ui.expect_text(CARGO_CREATION_NAME, name)
}

/// Fills the project form before the dropped click is injected.
pub fn prepare_cargo_creation(ui: &mut Ui<'_>) -> Outcome {
    enter_cargo_name(ui, "file", "new-project", "new-binary")
}

/// Opens the system chooser using the Binary button and checks delivery.
pub fn choose_cargo_binary(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(CARGO_CREATION_BINARY)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", CARGO_CREATION_BINARY),
            ("dialog.opened", "folder"),
        ],
    )
}

fn create_cargo_projects(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    prepare_cargo_creation(ui)?;
    ui.checkpoint("project-form")?;
    ui.click("dialog.cargo.new-project.close")?;
    ui.expect_absent(CARGO_CREATION_NAME)?;
    prepare_cargo_creation(ui)?;
    choose_cargo_binary(ui)?;
    ui.choose_folder(None)?;
    ui.expect_no_trace(mark, "cargo.creation_started")?;

    enter_cargo_name(ui, "file", "new-project", "../outside")?;
    ui.press("enter")?;
    ui.expect_text_contains("status.message", "no path components")?;
    ui.expect_no_trace(mark, "cargo.creation_started")?;
    ui.click(CARGO_CREATION_NAME)?;
    ui.press("ctrl-a")?;
    ui.type_text("new-binary")?;
    ui.press("enter")?;
    choose_directory(ui, "standalone")?;
    ui.expect_text_contains("status.message", "Opened new-binary")?;
    ui.expect_present(&project_node("target:new-binary:bin:new-binary"))?;
    let main = "standalone/new-binary/src/main.rs";
    let original = ui.read_file(main)?;
    if !original.contains("fn main()") {
        return Err("Cargo did not generate a binary source".into());
    }
    ui.expect_trace_count(mark, "cargo.creation_started", "new-binary", 1)?;
    ui.checkpoint("binary-opened")?;

    prepare_cargo_creation(ui)?;
    choose_cargo_binary(ui)?;
    choose_directory(ui, "standalone")?;
    ui.expect_text_contains("status.message", "the destination already exists")?;
    ui.expect_file(main, &original)?;

    enter_cargo_name(ui, "file", "new-project", "1invalid")?;
    choose_cargo_binary(ui)?;
    choose_directory(ui, "standalone")?;
    ui.expect_text_contains("status.message", "Cannot create 1invalid: cargo new failed")?;
    ui.click(BOTTOM_OUTPUT)?;
    ui.expect_output_contains("invalid character")?;
    ui.expect_output_contains("/1invalid")?;
    ui.checkpoint("cargo-error")?;

    let manifest = "fixtures/workspace/Cargo.toml";
    let original = ui.read_file(manifest)?;
    let excludes = original.replace(
        "exclude = [\"greeting-macros\"]",
        "exclude = [\"greeting-macros\", \"off-tree\"]",
    );
    ui.change_file(manifest, FileChange::Write(&excludes))?;
    ui.press("ctrl-o")?;
    choose_directory(ui, "fixtures/workspace")?;
    ui.expect_text_contains("status.message", "Opened workspace")?;
    enter_cargo_name(ui, "project", "new-package", "new-library")?;
    ui.click(CARGO_CREATION_LIBRARY)?;
    ui.expect_text_contains("status.message", "Created workspace member")?;
    let member = "view.projects.tree.node.p2/unit:new-library";
    ui.expect_present(member)?;
    ui.checkpoint("workspace-member")?;

    let after_member = ui.read_file(manifest)?;
    enter_cargo_name(ui, "project", "new-package", "off-tree")?;
    ui.click(CARGO_CREATION_LIBRARY)?;
    ui.expect_text_contains(
        "status.message",
        "Cargo did not include the new package in this workspace",
    )?;
    ui.expect_absent("view.projects.tree.node.p2/unit:off-tree")?;
    ui.read_file("fixtures/workspace/off-tree/src/lib.rs")?;
    ui.expect_file(manifest, &after_member)?;
    ui.checkpoint("workspace-exclusion")
}

/// Opens the two finder fixture projects. The ignored file that `alpha`'s
/// ignore rule hides is created first: the fixture's own ignore rule keeps
/// it out of version control, so it cannot ship with the fixture.
fn open_finder_projects(ui: &mut Ui<'_>) -> Outcome {
    ui.change_file(
        "fixtures/finder-alpha/ignored.rs",
        FileChange::Write("ignored source\n"),
    )?;
    for (directory, name) in [
        ("fixtures/finder-alpha", "alpha"),
        ("fixtures/finder-beta", "beta"),
    ] {
        let mark = ui.trace_mark()?;
        request_open_folder(ui)?;
        ui.choose_folder(Some(directory))?;
        ui.expect_trace(
            mark,
            &[("dialog.closed", "folder"), ("project.opened", name)],
        )?;
    }
    Ok(())
}

/// Types `text` into the Find File filter and waits for the finished list to
/// show exactly `count` files.
fn find_files(ui: &mut Ui<'_>, text: &str, count: usize) -> Outcome {
    ui.click("doc.filter")?;
    ui.press("ctrl-a")?;
    ui.type_text(text)?;
    ui.expect_text("doc.filter", text)?;
    ui.wait_for("a finished file search", |snapshot| {
        snapshot
            .text("doc.summary")
            .is_some_and(|summary| summary.contains("files |"))
    })?;
    ui.expect_count("doc.row.", count).map(drop)
}

/// Records a checkpoint after requiring that the Find File summary, when it
/// is shown, does not report lost change notifications: a quiet index is
/// not rereading in a loop.
fn finder_checkpoint(ui: &mut Ui<'_>, name: &str) -> Outcome {
    let snapshot = ui.wait_for("a drawn window", |_| true)?;
    if let Some(summary) = snapshot.text("doc.summary")
        && summary.contains("were lost")
    {
        return Err(format!(
            "the file list reports lost notifications: {summary}"
        ));
    }
    ui.checkpoint(name)
}

/// Requires that one request to open a file ran the command once and failed
/// nowhere, as a keystroke that also submits the filter would.
fn opened_once_by_command(ui: &mut Ui<'_>, mark: u64) -> Outcome {
    ui.expect_no_trace(mark, "command.failed")?;
    ui.expect_trace_count(mark, "command.executed", "finder.open", 1)
}

/// Runs a Tools menu item by pointer.
fn tools_item(ui: &mut Ui<'_>, item: &str) -> Outcome {
    ui.click("menu.tools")?;
    ui.click(&format!("menu.tools.{item}"))
}

fn file_finder_search_and_open(ui: &mut Ui<'_>) -> Outcome {
    open_finder_projects(ui)?;
    search_and_open_files(ui)
}

fn project_row_icons(ui: &mut Ui<'_>) -> Outcome {
    expect_restored_projects(
        ui,
        "Restored 3 projects; 1 could not be reopened (see Output)",
    )?;
    open_git_changes(ui)?;
    let modified = git::git_row(ui, &format!(":file:{}", git::LONG_GENERATED_FILE))?;
    expect_label(
        ui,
        &modified,
        &format!("{} [Modified]", git::LONG_GENERATED_FILE),
    )?;
    let deleted = git::git_row(ui, &format!(":file:{}", git::REMOVED_GENERATED_FILE))?;
    expect_label(
        ui,
        &deleted,
        &format!("{} [Deleted]", git::REMOVED_GENERATED_FILE),
    )?;
    ui.click(&modified)?;
    ui.expect_selected(&modified, true)?;
    ui.checkpoint("changes-icons")?;

    prepare_module_tree(ui)?;
    expand_module_tree(ui)?;
    let bin = project_node(BIN_MODULES);
    reveal_project_item(ui, &project_node(MODULE_BIN))?;
    ui.click(&format!("{}.disclosure", project_node(MODULE_BIN)))?;
    let executable = format!("{bin}/mod/executable:1");
    reveal_project_item(ui, &executable)?;
    ui.double_click(&executable)?;
    expect_module_source(ui, "main.rs", "mod executable {", "Ln 1, Col 5")?;
    ui.checkpoint("project-and-module-icons")?;
    let module_project = project_node("project");
    reveal_project_item(ui, &module_project)?;
    ui.click(&module_project)?;

    let git_src = "view.projects.tree.node.p3/file:src";
    reveal_project_item(ui, git_src)?;
    ui.click(git_src)?;
    let git_note = format!("{git_src}/note.txt");
    expect_label(ui, &git_note, "note.txt [Modified]")?;
    let git_generated = "view.projects.tree.node.p3/file:generated";
    reveal_project_item(ui, git_generated)?;
    ui.click(git_generated)?;
    let modified = format!(
        "view.projects.tree.node.p3/file:{}",
        git::LONG_GENERATED_FILE
    );
    reveal_project_item(ui, &modified)?;
    let filename = Path::new(git::LONG_GENERATED_FILE)
        .file_name()
        .expect("the generated fixture has a filename")
        .to_string_lossy();
    expect_label(ui, &modified, &format!("{filename} [Modified]"))?;
    let deleted = format!(
        "view.projects.tree.node.p3/git-deleted:file:{}",
        git::REMOVED_GENERATED_FILE
    );
    reveal_project_item(ui, &deleted)?;
    expect_label(
        ui,
        &deleted,
        &format!("{} [Deleted]", git::REMOVED_GENERATED_FILE),
    )?;
    let generated = "view.projects.tree.node.p2/file:generated";
    reveal_project_item(ui, generated)?;
    ui.click(generated)?;
    ui.expect_text(generated, "expanded")?;
    let schema = format!("{generated}/schema.rs");
    reveal_project_item(ui, &schema)?;
    let warning = ui.wait_for("a project with failed discovery", |snapshot| {
        snapshot
            .with_prefix("view.projects.tree.node.discovery-")
            .iter()
            .any(|row| row.label.starts_with("⚠ unhealthy-project"))
    })?;
    let warning = &warning.with_prefix("view.projects.tree.node.discovery-")[0].id;
    reveal_project_item(ui, warning)?;
    ui.checkpoint("active-project-and-warning")?;

    ui.press("ctrl-p")?;
    ui.expect_focused("doc.filter")?;
    find_files(ui, "reader alpha", 1)?;
    ui.checkpoint("finder-file-icon")?;
    find_files(ui, "schema", 0)?;
    ui.press("ctrl-shift-g")?;
    ui.expect_text_contains("doc.row.0", "Generated")?;
    ui.checkpoint("finder-generated-icon")?;
    ui.click("doc.row.0")?;
    ui.expect_selected("doc.row.0", true)?;
    ui.click("doc.filter")?;
    ui.expect_focused("doc.filter")?;
    let mark = ui.trace_mark()?;
    ui.press("enter")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "enter"),
            ("document.opened", "/finder-alpha/generated/schema.rs"),
        ],
    )?;
    ui.expect_text_contains("doc.source", "generated source")?;

    open_project_text_search(ui)?;
    ui.type_text("source")?;
    ui.click("doc.project-search.generated")?;
    ui.click(SEARCH_START)?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Search complete · 2 matches in 2 files")?;
    ui.expect_text_contains("doc.project-search.file.0", "alpha /")?;
    ui.checkpoint("search-result-icons")?;
    let results = ui.expect_count("doc.project-search.match.", 2)?;
    let reader = results
        .with_prefix("doc.project-search.match.")
        .into_iter()
        .find(|row| row.label.ends_with("alpha source"))
        .ok_or("missing match in reader.rs")?;
    ui.click(&reader.id)?;
    ui.expect_text_contains("doc.source", "alpha source")
}

/// Search Results coverage with native keyboard and pointer input.
pub const PROJECT_TEXT_SEARCH: &str = "project-text-search";

/// Drops the shortcut after the search fixture projects are open.
pub const DROPPED_PROJECT_SEARCH: &str = "dropped-project-search-shortcut";
/// Native preview, confirmation and undo for project replacements.
pub const PROJECT_REPLACEMENT: &str = "project-replacement";
/// Drops the explicit replacement confirmation click.
pub const DROPPED_PROJECT_REPLACEMENT: &str = "dropped-project-replacement-confirmation";
/// Private marker used to pause replacement disk preflight.
pub const REPLACE_CHECK_PAUSE: &str = "pause-replacement-check";
/// Private marker used to pause a result batch before delivery.
pub const SEARCH_PAUSE: &str = "pause-search";

const SEARCH_QUERY: &str = "doc.project-search.query";
const SEARCH_INCLUDE: &str = "doc.project-search.include";
const SEARCH_EXCLUDE: &str = "doc.project-search.exclude";
const SEARCH_START: &str = "doc.project-search.start";
const SEARCH_SUMMARY: &str = "doc.project-search.summary";
const REPLACE_TEXT: &str = "doc.project-replace.text";
const REPLACE_PREVIEW: &str = "doc.project-replace.preview";
const REPLACE_APPLY: &str = "doc.project-replace.apply";
const REPLACE_CANCEL: &str = "doc.project-replace.cancel";
const REPLACE_CLOSED: &str = "fixtures/finder-beta/replace-closed.txt";
const REPLACE_EXCLUDED: &str = "fixtures/finder-beta/replace-excluded.txt";
const REPLACE_OPEN: &str = "fixtures/finder-beta/replace-open.txt";
const REPLACE_STALE: &str = "fixtures/finder-beta/replace-stale.txt";

/// Opens the search and prepares a checked preview using real input.
pub fn prepare_project_replacement(ui: &mut Ui<'_>) -> Outcome {
    open_finder_projects(ui)?;
    for (file, text) in [
        (REPLACE_CLOSED, "old10\n"),
        (REPLACE_EXCLUDED, "old20\n"),
        (REPLACE_OPEN, "old30 old31\n"),
        (REPLACE_STALE, "old40\n"),
    ] {
        ui.change_file(file, FileChange::Write(text))?;
    }
    ui.press("ctrl-alt-o")?;
    ui.choose_file(Some(REPLACE_OPEN))?;
    ui.expect_text_contains("doc.source", "old30 old31")?;
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text("draft old30 old31")?;

    open_project_text_search(ui)?;
    set_search_field(ui, SEARCH_QUERY, "(?<key>old)([0-9]+)")?;
    ui.click("doc.project-search.regex")?;
    set_search_field(ui, SEARCH_INCLUDE, "replace-*.txt")?;
    ui.press("enter")?;
    ui.expect_text_contains(SEARCH_SUMMARY, "5 matches in 4 files")?;
    choose(ui, "edit", "replace-in-projects")?;
    ui.expect_focused(REPLACE_TEXT)?;
    set_search_field(ui, REPLACE_TEXT, "$2-${key}")?;
    ui.click(REPLACE_PREVIEW)?;
    ui.expect_text_contains("doc.project-replace.match.5", "old30\" → \"30-old")?;
    ui.expect_text_contains("doc.project-replace.match.6", "old31\" → \"31-old")?;
    ui.expect_file(REPLACE_CLOSED, "old10\n")
}

/// Clicks confirmation and requires that the actual control received the input.
pub fn confirm_project_replacement(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(REPLACE_APPLY)?;
    ui.expect_trace(mark, &[("ui.activate", REPLACE_APPLY)])
}

/// Checks the negative control left the original file and review in place.
pub fn expect_project_replacement_pending(ui: &mut Ui<'_>) -> Outcome {
    ui.visible(REPLACE_APPLY)?;
    ui.expect_file(REPLACE_CLOSED, "old10\n")
}

fn project_replacement(ui: &mut Ui<'_>) -> Outcome {
    prepare_project_replacement(ui)?;
    ui.checkpoint("preview")?;
    let diff = "doc.project-replace.diff.replace-closed.txt";
    for collapsed in [true, false] {
        let header = ui.visible(diff)?.bounds;
        ui.click_at(header.x - 15., header.center().1)?;
        ui.expect_selected(diff, collapsed)?;
    }
    ui.click(REPLACE_CANCEL)?;
    ui.expect_absent(REPLACE_APPLY)?;
    ui.expect_focused(REPLACE_TEXT)?;
    ui.expect_file(REPLACE_CLOSED, "old10\n")?;
    ui.checkpoint("cancelled")?;

    let mark = ui.trace_mark()?;
    ui.press("ctrl-shift-h")?;
    ui.expect_trace(mark, &[("ui.activate", "key.ctrl-shift-h")])?;
    ui.expect_focused(REPLACE_TEXT)?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.project-replace.match.5", "old30\" → \"30-old")?;
    set_search_field(ui, SEARCH_INCLUDE, "replace-closed.txt")?;
    ui.expect_absent(REPLACE_APPLY)?;
    ui.expect_file(REPLACE_CLOSED, "old10\n")?;
    ui.expect_file(REPLACE_OPEN, "old30 old31\n")?;
    ui.checkpoint("scope-changed")?;
    ui.click(REPLACE_PREVIEW)?;
    ui.expect_text_contains(SEARCH_SUMMARY, "1 match in 1 file")?;
    ui.expect_text_contains("doc.project-replace.file.0", "replace-closed.txt")?;
    ui.expect_absent("doc.project-replace.file.2")?;
    set_search_field(ui, SEARCH_INCLUDE, "replace-*.txt")?;
    ui.expect_absent(REPLACE_APPLY)?;
    ui.click(REPLACE_PREVIEW)?;
    ui.expect_selected("doc.project-replace.file.2", true)?;
    ui.click("doc.project-replace.file.2")?;
    ui.expect_selected("doc.project-replace.file.2", false)?;
    ui.expect_selected("doc.project-replace.match.3", false)?;
    ui.click("doc.project-replace.match.6")?;
    ui.expect_selected("doc.project-replace.match.6", false)?;
    ui.checkpoint("selected")?;

    ui.change_file(REPLACE_STALE, FileChange::Write("external old99\n"))?;
    confirm_project_replacement(ui)?;
    ui.expect_text_contains(
        SEARCH_SUMMARY,
        "Applied project replacement in 2 files · 1 skipped",
    )?;
    ui.expect_text_contains("doc.project-replace.skipped.0", "replace-stale.txt")?;
    ui.expect_file(REPLACE_CLOSED, "10-old\n")?;
    ui.expect_file(REPLACE_EXCLUDED, "old20\n")?;
    ui.expect_file(REPLACE_STALE, "external old99\n")?;
    ui.expect_file(REPLACE_OPEN, "old30 old31\n")?;
    ui.checkpoint("applied")?;
    ui.press("ctrl-alt-o")?;
    ui.choose_file(Some(REPLACE_OPEN))?;
    ui.expect_text_contains("doc.source", "draft 30-old old31")?;
    let (source_tab, _) = selected_document(ui, "projects.source")?;

    let mark = ui.trace_mark()?;
    choose(ui, "edit", "undo-project-replacement")?;
    ui.expect_trace(
        mark,
        &[("command.executed", "finder.undo-project-replacement")],
    )?;
    ui.expect_text("status.message", "Undid project replacement in 2 files")?;
    ui.expect_file(REPLACE_CLOSED, "old10\n")?;
    ui.expect_text_contains("doc.source", "draft old30 old31")?;
    ui.checkpoint("undone")?;

    ui.press("ctrl-shift-h")?;
    ui.expect_focused(REPLACE_TEXT)?;
    set_search_field(ui, SEARCH_INCLUDE, "replace-open.txt")?;
    ui.click(REPLACE_PREVIEW)?;
    ui.expect_text_contains("doc.project-replace.match.1", "old30\" → \"30-old")?;
    ui.change_file(REPLACE_OPEN, FileChange::Write("old30 old31\n"))?;
    ui.change_file(REPLACE_CHECK_PAUSE, FileChange::Write("armed"))?;
    confirm_project_replacement(ui)?;
    ui.expect_file(REPLACE_CHECK_PAUSE, "checking")?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Applying project replacement")?;
    ui.click("menu.view")?;
    ui.expect_present("menu.view.toggle-left-dock")?;
    ui.checkpoint("preflight-responsive")?;
    ui.press("escape")?;
    ui.expect_absent("menu.view.toggle-left-dock")?;
    ui.change_file(REPLACE_CHECK_PAUSE, FileChange::Remove)?;
    ui.expect_text_contains(SEARCH_SUMMARY, "No changes to apply · 1 skipped")?;
    ui.expect_text_contains("doc.project-replace.skipped.0", "replace-open.txt")?;
    ui.expect_file(REPLACE_OPEN, "old30 old31\n")?;
    ui.checkpoint("open-file-skipped")?;
    ui.click(&source_tab)?;
    ui.expect_text_contains("doc.source", "draft old30 old31")
}

fn project_text_search(ui: &mut Ui<'_>) -> Outcome {
    prepare_project_text_search(ui)?;
    ui.checkpoint("search-projects-opened")?;
    search_projects_with_input(ui)
}

/// Opens the native search document using the global shortcut after projects are open.
pub fn open_project_text_search(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-shift-f")?;
    ui.expect_trace(mark, &[("ui.activate", "key.ctrl-shift-f")])?;
    ui.expect_focused(SEARCH_QUERY)
}

/// Opens the same pair of projects for the dropped-input control.
pub fn prepare_project_text_search(ui: &mut Ui<'_>) -> Outcome {
    open_finder_projects(ui)?;
    ui.expect_selected(PROJECTS_TAB, true)?;
    expect_label(ui, &project_node("project"), "alpha (Files)")?;
    expect_label(ui, "view.projects.tree.node.p2/project", "beta (Files)")
}

fn search_projects_with_input(ui: &mut Ui<'_>) -> Outcome {
    open_project_text_search(ui)?;
    ui.type_text("source")?;
    ui.expect_text(SEARCH_QUERY, "source")?;
    ui.press("enter")?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Search complete · 1 match in 1 file")?;
    ui.expect_text_contains("doc.project-search.file.0", "beta / src/reader.rs")?;
    let mark = ui.trace_mark()?;
    ui.click("doc.project-search.match.1")?;
    ui.expect_trace(mark, &[("document.opened", BETA_READER)])?;
    expect_active_source(ui, BETA_READER)?;
    ui.expect_text_contains("doc.position", "Ln 1, Col 6 ")?;
    ui.expect_text("doc.source", "beta source")?;
    ui.checkpoint("first-search-hit")?;
    expect_document(ui, "beta source\n")?;
    ui.press("ctrl-a")?;
    ui.type_text("beta source")?;
    ui.press("end")?;
    ui.press("enter")?;
    ui.type_text("x TOKEN token TOKENS")?;
    place_cursor(ui, 1, 1)?;

    ui.click("menu.edit")?;
    ui.click("menu.edit.find-in-projects")?;
    ui.expect_focused(SEARCH_QUERY)?;
    set_search_field(ui, SEARCH_QUERY, "T.KEN")?;
    for id in ["regex", "case", "word", "all"] {
        let control = format!("doc.project-search.{id}");
        ui.click(&control)?;
        ui.expect_selected(&control, true)?;
    }
    set_search_field(ui, SEARCH_INCLUDE, "src/*.rs")?;
    set_search_field(ui, SEARCH_EXCLUDE, "**/reader.rs")?;
    ui.click(SEARCH_START)?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Search complete · 0 matches in 0 files")?;

    set_search_field(ui, SEARCH_EXCLUDE, "**/unused.rs")?;
    ui.click(SEARCH_START)?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Search complete · 1 match in 1 file")?;
    ui.expect_text_contains("doc.project-search.match.1", "2:3  x TOKEN token TOKENS")?;
    ui.checkpoint("unsaved-match")?;
    ui.click("doc.project-search.match.1")?;
    expect_active_source(ui, BETA_READER)?;
    ui.expect_text_contains("doc.position", "Ln 2, Col 3 ")?;
    ui.checkpoint("jumped-to-match")?;
    ui.press("alt-left")?;
    ui.expect_text_contains("doc.position", "Ln 1, Col 1")?;

    open_project_text_search(ui)?;
    for id in ["regex", "case", "word"] {
        let control = format!("doc.project-search.{id}");
        ui.click(&control)?;
        ui.expect_selected(&control, false)?;
    }
    set_search_field(ui, SEARCH_QUERY, "source")?;
    set_search_field(ui, SEARCH_INCLUDE, "")?;
    set_search_field(ui, SEARCH_EXCLUDE, "")?;
    ui.click(SEARCH_START)?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Search complete · 2 matches in 2 files")?;
    ui.click("doc.project-search.generated")?;
    ui.expect_selected("doc.project-search.generated", true)?;
    ui.click(SEARCH_START)?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Search complete · 3 matches in 3 files")?;
    ui.checkpoint("all-projects")?;

    oversize_search_paste(ui)?;
    stop_active_search(ui)?;

    ui.click(SEARCH_START)?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Search complete · 3 matches in 3 files")?;
    ui.click("menu.file")?;
    ui.click("menu.file.close-project")?;
    ui.expect_text_contains(SEARCH_SUMMARY, "2 matches in 2 files")?;
    ui.expect_count("doc.project-search.file.", 2)?;
    ui.checkpoint("project-closed")
}

fn oversize_search_paste(ui: &mut Ui<'_>) -> Outcome {
    const WARNING: &str = "doc.project-search.field-warning";
    const LIMIT: &str = "Search text and each glob field are limited to 4,096 bytes";
    let text = format!("oversized-paste{}", "x".repeat(32 * 1024));
    ui.change_file("search-paste.txt", FileChange::Write(&text))?;
    ui.press("ctrl-alt-o")?;
    ui.choose_file(Some("search-paste.txt"))?;
    ui.expect_text_contains("doc.source", "oversized-paste")?;
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.press("ctrl-c")?;
    open_project_text_search(ui)?;
    for (field, original) in [
        (SEARCH_QUERY, "source"),
        (SEARCH_INCLUDE, ""),
        (SEARCH_EXCLUDE, ""),
    ] {
        ui.click(field)?;
        ui.press("ctrl-a")?;
        ui.press("ctrl-v")?;
        ui.expect_text(WARNING, LIMIT)?;
        ui.expect_text(field, original)?;
        if field == SEARCH_QUERY {
            ui.checkpoint("oversized-paste")?;
            ui.change_file(SEARCH_PAUSE, FileChange::Write("armed"))?;
            ui.press("enter")?;
            ui.expect_file(SEARCH_PAUSE, "paused")?;
            ui.expect_text_contains(SEARCH_SUMMARY, "Searching… · 1 match in 1 file")?;
            ui.expect_text(WARNING, LIMIT)?;
            ui.change_file(SEARCH_PAUSE, FileChange::Remove)?;
            ui.expect_text_contains(SEARCH_SUMMARY, "Search complete · 3 matches in 3 files")?;
            ui.expect_text(WARNING, LIMIT)?;
            ui.checkpoint("retained-query")?;
        }
        set_search_field(ui, field, "ok")?;
        ui.expect_absent(WARNING)?;
        set_search_field(ui, field, original)?;
    }
    Ok(())
}

fn stop_active_search(ui: &mut Ui<'_>) -> Outcome {
    const FIRST_MATCH: &str = "doc.project-search.match.1";
    ui.change_file(SEARCH_PAUSE, FileChange::Write("armed"))?;
    ui.click(SEARCH_START)?;
    ui.expect_file(SEARCH_PAUSE, "paused")?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Searching… · 1 match in 1 file")?;
    let retained = ui.visible(FIRST_MATCH)?.label;
    let mark = ui.trace_mark()?;
    ui.click("doc.project-search.stop")?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Stopped · 1 match in 1 file")?;
    ui.change_file(SEARCH_PAUSE, FileChange::Remove)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "doc.project-search.stop"),
            ("project-search.delivery", "released"),
        ],
    )?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Stopped · 1 match in 1 file")?;
    ui.expect_text(FIRST_MATCH, &retained)?;
    ui.expect_count("doc.project-search.match.", 1)?;
    ui.checkpoint("stopped-search")
}

fn set_search_field(ui: &mut Ui<'_>, id: &str, text: &str) -> Outcome {
    ui.click(id)?;
    ui.press("ctrl-a")?;
    if text.is_empty() {
        ui.press("backspace")?;
    } else {
        ui.type_text(text)?;
    }
    ui.expect_text(id, text)
}

/// The Find File workflow for the projects `alpha` and `beta`, which are
/// already open and each hold `src/reader.rs`. `alpha` also has a generated
/// file and an `ignored.rs` that its `.gitignore` hides, which the caller must
/// have created before the project was opened. Every Find File control is operated.
pub fn search_and_open_files(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-p")?;
    ui.expect_focused("doc.filter")?;
    find_files(ui, "reader", 2)?;
    let snapshot = ui.expect_count("doc.row.", 2)?;
    let rows: Vec<&str> = snapshot
        .with_prefix("doc.row.")
        .iter()
        .filter_map(|row| snapshot.text(&row.id))
        .collect();
    if !(rows.iter().any(|row| row.contains("alpha"))
        && rows.iter().any(|row| row.contains("beta")))
    {
        return Err(format!("equal names must show their projects: {rows:?}"));
    }
    ui.click("doc.row.1")?;
    ui.expect_selected("doc.row.1", true)?;
    ui.press("alt-up")?;
    ui.expect_selected("doc.row.0", true)?;
    ui.press("alt-down")?;
    ui.expect_selected("doc.row.1", true)?;
    finder_checkpoint(ui, "duplicate-names-by-project")?;

    find_files(ui, "reader beta", 1)?;
    ui.expect_text_contains("doc.row.0", "beta")?;
    let mark = ui.trace_mark()?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.source", "beta source")?;
    ui.expect_no_trace(mark, "command.failed")?;
    finder_checkpoint(ui, "opened-by-enter")?;

    ui.press("ctrl-p")?;
    ui.expect_focused("doc.filter")?;
    find_files(ui, "ignored", 0)?;
    find_files(ui, "schema", 0)?;
    ui.expect_text_contains("doc.summary", "generated excluded")?;
    ui.press("ctrl-shift-g")?;
    ui.expect_count("doc.row.", 1)?;
    ui.expect_text_contains("doc.row.0", "Generated")?;
    ui.expect_text_contains("doc.summary", "generated included")?;
    finder_checkpoint(ui, "generated-included")?;
    tools_item(ui, "include-generated-sources")?;
    ui.expect_count("doc.row.", 0)?;
    ui.expect_text_contains("doc.summary", "generated excluded")?;

    find_files(ui, "reader", 2)?;
    ui.click("doc.row.1")?;
    tools_item(ui, "previous-result")?;
    ui.expect_selected("doc.row.0", true)?;
    tools_item(ui, "next-result")?;
    ui.expect_selected("doc.row.1", true)?;
    let mark = ui.trace_mark()?;
    tools_item(ui, "open-selected-file")?;
    ui.expect_text_contains("doc.source", "source")?;
    opened_once_by_command(ui, mark)?;
    finder_checkpoint(ui, "opened-by-menu")?;

    tools_item(ui, "find-file")?;
    ui.expect_focused("doc.filter")?;
    find_files(ui, "reader alpha", 1)?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-enter")?;
    ui.expect_text_contains("doc.source", "alpha source")?;
    opened_once_by_command(ui, mark)?;
    ui.press("ctrl-p")?;
    find_files(ui, "reader beta", 1)?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-enter")?;
    ui.expect_text_contains("doc.source", "beta source")?;
    opened_once_by_command(ui, mark)?;
    let snapshot = ui.wait_for("one source tab per file", |_| true)?;
    let tabs = snapshot
        .with_prefix("doc.tab.projects.source:")
        .iter()
        .filter(|tab| !tab.id.ends_with(".close"))
        .count();
    if tabs != 2 {
        return Err(format!(
            "reopening a file must reuse its tab, found {tabs} tabs"
        ));
    }
    ui.press("ctrl-shift-r")?;
    ui.press("ctrl-p")?;
    ui.expect_count("doc.row.", 1)?;
    tools_item(ui, "refresh-file-list")?;
    ui.expect_count("doc.row.", 1)?;
    finder_checkpoint(ui, "shared-documents-and-refresh")
}

/// The two files the navigation history workflow jumps between.
const ALPHA_READER: &str = "fixtures/finder-alpha/src/reader.rs";
const BETA_READER: &str = "fixtures/finder-beta/src/reader.rs";

/// Lines `<name> line 1` to `<name> line 60`.
fn numbered_lines(name: &str) -> String {
    (1..=60)
        .map(|line| format!("{name} line {line}\n"))
        .collect()
}

/// Opens `project`'s `reader.rs` with Find File.
fn find_reader(ui: &mut Ui<'_>, project: &str) -> Outcome {
    ui.press("ctrl-p")?;
    ui.expect_focused("doc.filter")?;
    find_files(ui, &format!("reader {project}"), 1)?;
    ui.press("ctrl-enter")?;
    expect_place(ui, project, 1, 1)
}

/// Waits until the editor shows `project`'s numbered text with the cursor at
/// `line` and `column`.
fn expect_place(ui: &mut Ui<'_>, project: &str, line: usize, column: usize) -> Outcome {
    let position = format!("Ln {line}, Col {column} ");
    let text = format!("{project} line {line}");
    ui.wait_for(
        &format!("`doc.position` {position}in {project}"),
        |snapshot| {
            (snapshot.text("doc.position")).is_some_and(|shown| shown.contains(&position))
                && snapshot.text("doc.source") == Some(text.as_str())
        },
    )
    .map(drop)
}

/// Requires that Go > `item` is shown disabled with `reason`, records the open
/// menu, then closes it.
fn expect_go_disabled(ui: &mut Ui<'_>, item: &str, reason: &str) -> Outcome {
    let checkpoint = format!("go-menu-without-{item}");
    ui.click("menu.go")?;
    let item = format!("menu.go.{item}");
    let node = ui.visible(&item)?;
    if node.disabled_reason.as_deref() != Some(reason) {
        return Err(format!(
            "`{item}` is disabled with {:?}, not {reason:?}",
            node.disabled_reason
        ));
    }
    ui.checkpoint(&checkpoint)?;
    ui.press("escape")?;
    ui.expect_absent(&item)
}

/// With both finder fixture projects not yet open, opens them with long
/// numbered readers and jumps from `alpha` line 1 to its line 40 with Go to
/// Line, then to `beta` with Find File.
pub fn prepare_navigation_history(ui: &mut Ui<'_>) -> Outcome {
    ui.change_file(ALPHA_READER, FileChange::Write(&numbered_lines("alpha")))?;
    ui.change_file(BETA_READER, FileChange::Write(&numbered_lines("beta")))?;
    open_finder_projects(ui)?;
    jump_between_readers(ui)
}

/// With both finder fixture projects open and their readers numbered, makes
/// the jumps [`walk_navigation_history`] walks back over.
pub fn jump_between_readers(ui: &mut Ui<'_>) -> Outcome {
    find_reader(ui, "alpha")?;
    go_to(ui, "40:3", "Ln 40, Col 3", "alpha line 40")?;
    find_reader(ui, "beta")
}

/// From [`prepare_navigation_history`], walks back to the start and forward
/// again by shortcut and by menu, ending at `alpha` line 40.
pub fn walk_navigation_history(ui: &mut Ui<'_>) -> Outcome {
    ui.press("alt-left")?;
    expect_place(ui, "alpha", 40, 3)?;
    ui.checkpoint("back-by-shortcut")?;
    ui.press("alt-left")?;
    expect_place(ui, "alpha", 1, 1)?;
    ui.press("alt-right")?;
    expect_place(ui, "alpha", 40, 3)?;
    let mark = ui.trace_mark()?;
    choose(ui, "go", "forward")?;
    expect_place(ui, "beta", 1, 1)?;
    ui.expect_trace_count(mark, "command.executed", "editor.forward", 1)?;
    ui.checkpoint("forward-by-menu")?;
    let mark = ui.trace_mark()?;
    choose(ui, "go", "back")?;
    expect_place(ui, "alpha", 40, 3)?;
    ui.expect_trace_count(mark, "command.executed", "editor.back", 1)
}

/// Closes the tab of the document in front.
fn close_front_document(ui: &mut Ui<'_>) -> Outcome {
    let (tab, _) = selected_document(ui, "projects.source")?;
    ui.press("ctrl-w")?;
    ui.expect_absent(&tab)
}

fn navigation_history(ui: &mut Ui<'_>) -> Outcome {
    prepare_navigation_history(ui)?;
    expect_go_disabled(ui, "forward", "No later location")?;
    walk_navigation_history(ui)?;

    // A closed file is opened again.
    ui.press("alt-right")?;
    expect_place(ui, "beta", 1, 1)?;
    close_front_document(ui)?;
    expect_place(ui, "alpha", 40, 3)?;
    go_to(ui, "2", "Ln 2, Col 1", "alpha line 2")?;
    find_reader(ui, "beta")?;
    go_to(ui, "55:4", "Ln 55, Col 4", "beta line 55")?;
    go_to(ui, "5", "Ln 5, Col 1", "beta line 5")?;
    ui.press("alt-left")?;
    expect_place(ui, "beta", 55, 4)?;
    ui.press("alt-left")?;
    expect_place(ui, "beta", 1, 1)?;
    ui.press("alt-left")?;
    expect_place(ui, "alpha", 2, 1)?;
    ui.press("alt-right")?;
    expect_place(ui, "beta", 1, 1)?;
    ui.press("alt-right")?;
    expect_place(ui, "beta", 55, 4)?;
    ui.press("alt-left")?;
    ui.press("alt-left")?;
    expect_place(ui, "alpha", 2, 1)?;

    // The closed file is now shorter than the places in it.
    let tabs = source_tabs(ui)?;
    let beta = (tabs.iter())
        .find(|tab| tab.ends_with("finder-beta/src/reader.rs"))
        .ok_or_else(|| format!("no tab for the beta reader among {tabs:?}"))?;
    ui.click(&format!("{beta}.close"))?;
    ui.expect_absent(beta)?;
    ui.change_file(BETA_READER, FileChange::Write("beta one\nbeta two"))?;
    ui.press("alt-right")?;
    ui.expect_text("doc.source", "beta one")?;
    ui.press("alt-right")?;
    ui.expect_text("doc.source", "beta two")?;
    ui.expect_text_contains("doc.position", "Ln 2, Col 9 ")?;
    ui.checkpoint("reopened-and-clamped")?;

    // A place whose file was removed is skipped with a message. Only alpha's
    // places are left behind the first line of beta.
    ui.press("alt-left")?;
    ui.expect_text("doc.source", "beta one")?;
    let tabs = source_tabs(ui)?;
    let alpha = (tabs.iter())
        .find(|tab| tab.ends_with("finder-alpha/src/reader.rs"))
        .ok_or_else(|| format!("no tab for the alpha reader among {tabs:?}"))?;
    ui.click(&format!("{alpha}.close"))?;
    ui.expect_absent(alpha)?;
    ui.change_file(ALPHA_READER, FileChange::Remove)?;
    choose(ui, "go", "back")?;
    ui.expect_text_contains("status.message", "Skipped ")?;
    ui.expect_text_contains("status.message", "the file no longer exists")?;
    ui.expect_text("doc.source", "beta one")?;
    ui.checkpoint("removed-file-skipped")?;
    ui.click(BOTTOM_OUTPUT)?;
    ui.expect_output_contains("finder-alpha/src/reader.rs:2:1: the file no longer exists")?;
    expect_go_disabled(ui, "back", "No earlier location")
}

fn file_finder_live_changes(ui: &mut Ui<'_>) -> Outcome {
    const ALPHA: &str = "fixtures/finder-alpha";
    open_finder_projects(ui)?;
    ui.press("ctrl-p")?;
    find_files(ui, "created", 0)?;
    ui.change_file(
        &format!("{ALPHA}/src/created.rs"),
        FileChange::Write("new file\n"),
    )?;
    ui.expect_count("doc.row.", 1)?;
    ui.expect_text_contains("doc.row.0", "created.rs")?;
    finder_checkpoint(ui, "created-file-listed")?;

    ui.change_file(
        &format!("{ALPHA}/src/created.rs"),
        FileChange::Rename(&format!("{ALPHA}/src/renamed.rs")),
    )?;
    ui.expect_count("doc.row.", 0)?;
    find_files(ui, "renamed", 1)?;
    ui.change_file(&format!("{ALPHA}/src/renamed.rs"), FileChange::Remove)?;
    ui.expect_count("doc.row.", 0)?;
    finder_checkpoint(ui, "renamed-and-deleted-files")?;

    find_files(ui, "reader", 2)?;
    ui.change_file(
        &format!("{ALPHA}/.gitignore"),
        FileChange::Write("ignored.rs\nsrc/reader.rs\n"),
    )?;
    ui.expect_count("doc.row.", 1)?;
    ui.expect_text_contains("doc.row.0", "beta")?;
    finder_checkpoint(ui, "new-ignore-rule")?;
    ui.change_file(
        &format!("{ALPHA}/.gitignore"),
        FileChange::Write("ignored.rs\n"),
    )?;
    ui.expect_count("doc.row.", 2)?;

    // Beta was opened last, so it is the project that closes.
    ui.click("menu.file")?;
    ui.click("menu.file.close-project")?;
    ui.expect_count("doc.row.", 1)?;
    ui.expect_text_contains("doc.row.0", "alpha")?;
    ui.expect_text_contains("doc.summary", "1 project ")?;
    finder_checkpoint(ui, "project-closed")
}

/// Element id of the Settings document tab.
const SETTINGS_TAB: &str = "doc.tab.workbench.settings:all";
/// The File Finder setting in the Settings document.
const RESULT_LIMIT: &str = "doc.setting.file-finder.result-limit";
/// The core setting that needs a restart, in the Settings document.
const RESTORE_DOCUMENTS: &str = "doc.setting.workbench.restore-documents";

/// Native semantic highlighting and its setting.
pub const RUST_SEMANTIC_HIGHLIGHTING: &str = "rust-semantic-highlighting";
/// Gives painted glyphs enough interior pixels for the semantic color checks.
pub const SEMANTIC_FIXTURE_FONT_SIZE: u32 = 18;
/// Withdraws the keyboard text used to change the setting.
pub const DROPPED_SEMANTIC_SETTING: &str = "dropped-text-changing-semantic-highlighting";

/// Opens the editor settings using the File menu.
pub fn open_semantic_settings(ui: &mut Ui<'_>) -> Outcome {
    ui.click("menu.file")?;
    ui.click("menu.file.settings")?;
    ui.expect_selected(SETTINGS_TAB, true)
}

/// Enters and saves light-theme settings with semantic colors disabled.
pub fn disable_light_semantic_colors(ui: &mut Ui<'_>) -> Outcome {
    save_semantic_settings(ui, "# RetroWork user settings.", "light", false)
}

fn save_semantic_settings(ui: &mut Ui<'_>, heading: &str, theme: &str, enabled: bool) -> Outcome {
    edit_settings_file(
        ui,
        "doc.open-user",
        heading,
        &[
            "[editor]",
            &format!("semantic-highlighting = {enabled}"),
            &format!("font-size = {SEMANTIC_FIXTURE_FONT_SIZE}"),
            "[workbench]",
            &format!("theme = \"{theme}\""),
        ],
    )
}

fn rust_semantic_highlighting(ui: &mut Ui<'_>) -> Outcome {
    let main = select_workspace_main(ui)?;
    let tab = format!("doc.tab.projects.source:{main}");
    let expect_colors = |ui: &mut Ui<'_>, dark: bool, enabled| {
        let palette = [
            ("types", [0, 107, 107], [98, 218, 207]),
            ("traits", [48, 83, 165], [147, 175, 255]),
            ("functions", [112, 67, 142], [208, 168, 240]),
            ("macros", [133, 72, 7], [245, 188, 115]),
            ("mutable bindings", [159, 40, 99], [255, 155, 209]),
            ("lifetimes", [73, 99, 18], [182, 216, 123]),
            ("unsafe operations", [163, 41, 28], [255, 157, 139]),
        ];
        ui.expect_text("status.theme", if dark { "dark" } else { "light" })?;
        for (meaning, light, dark_color) in palette {
            let expected = if dark { dark_color } else { light };
            // Compare the glyph's solid foreground. Subpixel edges can
            // resemble a semantic color even in the syntax-only frame.
            ui.expect_painted("doc.source", meaning, enabled, |pixel| pixel == expected)?;
        }
        Ok(())
    };
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| expect_colors(ui, false, true))?;
    ui.checkpoint("light-semantic")?;

    open_semantic_settings(ui)?;
    expect_setting(
        ui,
        "doc.setting.editor.semantic-highlighting",
        "true (default)",
    )?;
    disable_light_semantic_colors(ui)?;
    ui.click(&tab)?;
    expect_colors(ui, false, false)?;
    ui.expect_painted("doc.source", "syntax keywords", true, keyword_colour)?;
    ui.checkpoint("light-syntax")?;

    open_semantic_settings(ui)?;
    save_semantic_settings(ui, "theme = \"light\"", "dark", false)?;
    ui.click(&tab)?;
    expect_colors(ui, true, false)?;
    ui.checkpoint("dark-syntax")?;

    open_semantic_settings(ui)?;
    save_semantic_settings(ui, "theme = \"dark\"", "dark", true)?;
    ui.click(&tab)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| expect_colors(ui, true, true))?;
    ui.checkpoint("dark-semantic")
}

/// Waits until the Settings document lists `id` with a value containing
/// `part`. The list draws only the settings that fit, so the search field
/// first narrows it to the setting's key.
fn expect_setting(ui: &mut Ui<'_>, id: &str, part: &str) -> Outcome {
    ui.expect_selected(SETTINGS_TAB, true)?;
    ui.click("doc.search")?;
    ui.press("ctrl-a")?;
    ui.type_text(id.strip_prefix("doc.setting.").unwrap_or(id))?;
    ui.expect_text_contains(id, part)
}

/// Opens a settings file from the Settings document with `button`, checks
/// the editor shows the file starting with `heading`, replaces its text by
/// typing `lines` and saves it.
fn edit_settings_file(ui: &mut Ui<'_>, button: &str, heading: &str, lines: &[&str]) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(button)?;
    let (_, title) = selected_document(ui, "projects.source")?;
    if title != "settings.toml" {
        return Err(format!("expected settings.toml to open, got {title:?}"));
    }
    ui.expect_trace(mark, &[("ui.activate", button)])?;
    ui.expect_text_contains("doc.source", heading)?;
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            ui.press("enter")?;
        }
        ui.type_text(line)?;
        // The editor reports the line that holds the cursor.
        ui.expect_text("doc.source", line)?;
    }
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")
}

fn settings_precedence_and_live_reload(ui: &mut Ui<'_>) -> Outcome {
    const ALPHA_SETTINGS: &str = "fixtures/finder-alpha/.retrowork/settings.toml";

    // The menu item opens the Settings document with every setting.
    let mark = ui.trace_mark()?;
    ui.click("menu.file")?;
    ui.click("menu.file.settings")?;
    ui.expect_selected(SETTINGS_TAB, true)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.file.settings"),
            ("command.executed", "workbench.show-settings"),
        ],
    )?;
    expect_setting(ui, RESULT_LIMIT, "200 (default)")?;
    expect_setting(
        ui,
        RESTORE_DOCUMENTS,
        "true (default) · Takes effect after a restart",
    )?;
    ui.expect_text_contains("doc.files", "config/settings.toml · Project file: none")?;
    ui.expect_present("doc.open-project")?;
    if !(ui.visible("doc.open-project")?.disabled_reason)
        .is_some_and(|reason| reason == "no project is open")
    {
        return Err("Open Project Settings File is available without a project".into());
    }
    ui.checkpoint("settings-listed")?;

    // The search field filters by key, description, value and source.
    ui.click("doc.search")?;
    ui.expect_focused("doc.search")?;
    ui.type_text("reopen")?;
    ui.expect_absent(RESULT_LIMIT)?;
    expect_setting(ui, RESTORE_DOCUMENTS, "true")?;
    ui.checkpoint("settings-filtered")?;
    ui.press("ctrl-a")?;
    ui.press("backspace")?;
    ui.expect_present("doc.setting.editor.font-family")?;

    // The user file opens with every setting described; saved edits apply.
    edit_settings_file(
        ui,
        "doc.open-user",
        "# RetroWork user settings.",
        &["[file-finder]", "result-limit = 5"],
    )?;
    ui.expect_output_contains("Settings applied from ")?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-alt-p")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "ctrl-alt-p"),
            ("command.executed", "workbench.show-settings"),
        ],
    )?;
    expect_setting(ui, RESULT_LIMIT, "5 (user file)")?;
    ui.checkpoint("user-value-applied")?;

    // A project's file overrides the user file.
    ui.press("ctrl-o")?;
    ui.choose_folder(Some("fixtures/finder-alpha"))?;
    ui.expect_text_contains("status.message", "Opened alpha")?;
    ui.click(SETTINGS_TAB)?;
    ui.expect_text_contains("doc.files", ALPHA_SETTINGS)?;
    edit_settings_file(
        ui,
        "doc.open-project",
        "# RetroWork project settings",
        &["[file-finder]", "result-limit = 1"],
    )?;
    ui.click(SETTINGS_TAB)?;
    expect_setting(ui, RESULT_LIMIT, "1 (project file)")?;
    ui.checkpoint("project-value-applied")?;

    // Find File applies the value without a restart.
    ui.press("ctrl-p")?;
    ui.wait_for("a finished file search", |snapshot| {
        snapshot
            .text("doc.summary")
            .is_some_and(|summary| summary.contains("files |"))
    })?;
    ui.expect_text_contains("doc.summary", "| first 1 shown")?;
    ui.expect_count("doc.row.", 1)?;
    ui.checkpoint("find-file-limited")?;

    // Another program writes invalid values: the whole file is rejected with
    // file, key and reason, and the last valid value stays in effect.
    ui.change_file(
        ALPHA_SETTINGS,
        FileChange::Replace("[file-finder]\nresult-limit = 0\ncolour = 1\n"),
    )?;
    ui.press("ctrl-alt-p")?;
    ui.expect_text_contains(
        "doc.problem.0",
        "finder-alpha/.retrowork/settings.toml: file-finder.colour: unknown setting",
    )?;
    ui.expect_text_contains(
        "doc.problem.1",
        "settings.toml: file-finder.result-limit: must be between 1 and 200",
    )?;
    expect_setting(ui, RESULT_LIMIT, "1 (project file)")?;
    ui.expect_output_contains("The last valid settings of ")?;
    ui.checkpoint("invalid-file-rejected")?;

    // A setting read only at start-up reports the value that waits for a restart.
    ui.change_file(
        crate::e2e::USER_SETTINGS,
        FileChange::Replace(
            "[file-finder]\nresult-limit = 5\n\n[workbench]\nrestore-documents = false\n",
        ),
    )?;
    expect_setting(
        ui,
        RESTORE_DOCUMENTS,
        "true (default) · Restart required: false applies after a restart",
    )?;
    ui.checkpoint("restart-pending")?;

    // The project settings follow the active project.
    ui.change_file(
        ALPHA_SETTINGS,
        FileChange::Replace("[file-finder]\nresult-limit = 2\n"),
    )?;
    expect_setting(ui, RESULT_LIMIT, "2 (project file)")?;
    ui.expect_absent("doc.problem.0")?;
    ui.press("ctrl-o")?;
    ui.choose_folder(Some("fixtures/finder-beta"))?;
    ui.expect_text_contains("status.message", "Opened beta")?;
    expect_setting(ui, RESULT_LIMIT, "5 (user file)")?;
    ui.expect_text_contains("doc.files", "finder-beta/.retrowork/settings.toml")?;
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("project"))?;
    expect_setting(ui, RESULT_LIMIT, "2 (project file)")?;
    ui.checkpoint("active-project-followed")
}

/// The theme setting in the Settings document.
const THEME_SETTING_ROW: &str = "doc.setting.workbench.theme";

/// A pixel of the dark theme's surfaces.
fn dark_surface([red, green, blue]: [u8; 3]) -> bool {
    red < 50 && green < 50 && blue < 50
}

/// A pixel of the light theme's surfaces.
fn light_surface([red, green, blue]: [u8; 3]) -> bool {
    red > 235 && green > 235 && blue > 235
}

/// Saves the active source under `path`, which names a new file of the
/// project, and waits until the editor shows the file as saved.
fn save_source_as(ui: &mut Ui<'_>, path: &str) -> Outcome {
    ui.press("ctrl-shift-s")?;
    ui.choose_save_path(Some(path))?;
    ui.expect_text("doc.save-state", "Saved")
}

/// Replaces the active source's text with `text`, which opens a block, and
/// checks that Enter and then Tab insert `after_enter` and `after_tab`.
pub fn indent_after_brace(
    ui: &mut Ui<'_>,
    text: &str,
    after_enter: &str,
    after_tab: &str,
) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text(text)?;
    ui.press("enter")?;
    ui.expect_text("doc.source", after_enter)?;
    ui.press("tab")?;
    ui.expect_text("doc.source", after_tab)
}

fn editor_and_appearance_settings(ui: &mut Ui<'_>) -> Outcome {
    // The Settings document lists every new setting with its default.
    ui.click("menu.file")?;
    ui.click("menu.file.settings")?;
    ui.expect_selected(SETTINGS_TAB, true)?;
    ui.checkpoint("settings-listed")?;
    expect_setting(ui, "doc.setting.editor.font-family", "\"\" (default)")?;
    expect_setting(ui, "doc.setting.editor.font-size", "13 (default)")?;
    expect_setting(ui, "doc.setting.editor.tab-width", "4 (default)")?;
    expect_setting(ui, "doc.setting.editor.insert-spaces", "true (default)")?;
    expect_setting(ui, THEME_SETTING_ROW, "\"light\" (default)")?;

    // A Rust source with the defaults: four spaces, the light theme.
    let main = open_workspace_main(ui)?;
    let main_tab = format!("doc.tab.projects.source:{main}");
    ui.expect_text("doc.indentation", "Spaces: 4 (settings)")?;
    ui.expect_text_contains("doc.font", "13px, rows 20px")?;
    ui.expect_text("status.theme", "light")?;
    let mark = ui.trace_mark()?;
    ui.click("doc.source")?;
    ui.press("ctrl-end")?;
    ui.press("enter")?;
    ui.press("tab")?;
    ui.expect_text("doc.source", "    ")?;
    ui.expect_trace(mark, &[("ui.key_down", "enter"), ("ui.key_down", "tab")])?;
    ui.expect_text_contains("doc.position", "Spaces: 4")?;
    ui.checkpoint("default-indentation")?;

    // Syntax colours and a rust-analyzer error in the light theme.
    ui.click(LANGUAGE_SERVERS_TAB)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "1", "0")
    })?;
    // The file's own keywords and strings are coloured, so little is typed
    // while rust-analyzer analyses each change.
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.type_text("mod missing;")?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.expect_text_contains("doc.diagnostics", "Error 1:1 unresolved module")
    })?;
    ui.click(PROBLEMS_TAB)?;
    row_where(ui, PROBLEM_ROW, |cells| {
        cells.starts_with("error\tunresolved module")
    })?;
    ui.expect_painted("doc.source", "keywords", true, keyword_colour)?;
    ui.expect_painted("doc.source", "strings", true, string_colour)?;
    ui.expect_painted("doc.source", "a light surface", true, light_surface)?;
    ui.checkpoint("light-syntax-and-diagnostics")?;

    // A saved settings file changes the workbench and the open editor at once.
    ui.press("ctrl-alt-p")?;
    edit_settings_file(
        ui,
        "doc.open-user",
        "# RetroWork user settings.",
        &[
            "[workbench]",
            "theme = \"dark\"",
            "[editor]",
            "font-size = 18",
            "tab-width = 2",
            "insert-spaces = false",
        ],
    )?;
    ui.expect_text("status.theme", "dark")?;
    ui.expect_painted("doc.source", "a dark surface", true, dark_surface)?;
    ui.click(&main_tab)?;
    ui.expect_text("doc.indentation", "Tabs: 2 (settings)")?;
    ui.expect_text_contains("doc.font", "18px, rows 27px")?;
    ui.expect_text_contains("doc.diagnostics", "Error 1:1 unresolved module")?;
    ui.click("doc.source")?;
    ui.press("ctrl-end")?;
    ui.press("tab")?;
    ui.expect_text_contains("doc.source", "\t")?;
    ui.checkpoint("dark-syntax-and-diagnostics")?;
    ui.press("ctrl-alt-p")?;
    expect_setting(ui, THEME_SETTING_ROW, "\"dark\" (user file)")?;
    expect_setting(ui, "doc.setting.editor.tab-width", "2 (user file)")?;
    ui.checkpoint("dark-settings")?;

    // An .editorconfig for the file takes precedence over the settings: its
    // width and spaces, in the file's new name.
    ui.click(&main_tab)?;
    ui.change_file(
        "fixtures/workspace/app/.editorconfig",
        FileChange::Write("root = true\n\n[*.rs]\nindent_style = space\nindent_size = 3\n"),
    )?;
    save_source_as(ui, "fixtures/workspace/app/src/second.rs")?;
    ui.expect_text("doc.indentation", "Spaces: 3 (.editorconfig)")?;
    indent_after_brace(ui, "fn g() {", "   ", "      ")?;
    ui.expect_text_contains("doc.position", "Spaces: 3")?;
    ui.checkpoint("editorconfig-indentation")?;

    // A rustfmt.toml takes precedence over both.
    ui.change_file(
        "fixtures/workspace/app/rustfmt.toml",
        FileChange::Write("hard_tabs = true\ntab_spaces = 2\n"),
    )?;
    save_source_as(ui, "fixtures/workspace/app/src/third.rs")?;
    ui.expect_text("doc.indentation", "Tabs: 2 (rustfmt.toml)")?;
    indent_after_brace(ui, "fn h() {", "\t", "\t\t")?;
    let (code_tab, _) = selected_document(ui, "projects.source")?;
    ui.checkpoint("rustfmt-indentation")?;

    // The theme follows the desktop, which the test session reports as light.
    ui.press("ctrl-alt-p")?;
    edit_settings_file(
        ui,
        "doc.open-user",
        // The open file keeps its cursor on the line last typed.
        "insert-spaces = false",
        &["[workbench]", "theme = \"system\""],
    )?;
    ui.expect_text("status.theme", "light")?;
    ui.expect_painted("doc.source", "a light surface", true, light_surface)?;
    ui.click(&code_tab)?;
    ui.checkpoint("system-theme")?;

    // An invalid theme is refused whole and the theme in effect stays.
    ui.press("ctrl-alt-p")?;
    edit_settings_file(
        ui,
        "doc.open-user",
        "theme = \"system\"",
        &["[workbench]", "theme = \"purple\""],
    )?;
    ui.click(BOTTOM_OUTPUT)?;
    ui.expect_output_contains("Settings file not applied")?;
    ui.expect_output_contains("workbench.theme")?;
    ui.press("ctrl-alt-p")?;
    ui.expect_text_contains("doc.problem.0", "workbench.theme")?;
    ui.expect_text("status.theme", "light")?;
    ui.checkpoint("invalid-theme-refused")
}

/// Element id of the context menu of Projects nodes.
const PROJECT_MENU: &str = "context.tree.projects.tree";
/// Element id of the context menu of Test Results nodes.
const TEST_MENU: &str = "context.tree.projects.tests";
/// Element id of the context menu of the editor.
const EDITOR_MENU: &str = "context.editor";

/// The item `item` of the open context menu `menu`.
fn context_item(menu: &str, item: &str) -> String {
    format!("{menu}.{item}")
}

/// Clicks item `item` of the open context menu `menu` and checks that the
/// menu closed and the click ran `command`.
fn choose_context(ui: &mut Ui<'_>, menu: &str, item: &str, command: &str) -> Outcome {
    let item = context_item(menu, item);
    let mark = ui.trace_mark()?;
    ui.click(&item)?;
    ui.expect_absent(menu)?;
    ui.expect_trace(
        mark,
        &[("ui.activate", &item), ("command.executed", command)],
    )
}

/// Fails unless item `item` of the open menu `menu` is disabled with a
/// reason that contains `reason`.
fn expect_disabled(ui: &mut Ui<'_>, menu: &str, item: &str, reason: &str) -> Outcome {
    let item = context_item(menu, item);
    let node = ui.visible(&item)?;
    match node.disabled_reason.as_deref() {
        Some(shown) if shown.contains(reason) => Ok(()),
        shown => Err(format!(
            "`{item}` is disabled with {shown:?}, not {reason:?}"
        )),
    }
}

/// Where a right-click lands on the character after the caret: just right
/// of the caret's left edge, halfway down its line.
fn caret_point(ui: &mut Ui<'_>) -> Outcome<(f32, f32)> {
    let caret = ui.visible("doc.caret")?;
    let place = caret.visible.expect("`visible` returned it");
    Ok((place.x + 1., place.y + place.height / 2.))
}

/// Moves the cursor of the focused source to `line` and `column` with the
/// keyboard and returns where a right-click lands there.
fn caret_at(ui: &mut Ui<'_>, line: usize, column: usize) -> Outcome<(f32, f32)> {
    ui.press("ctrl-home")?;
    for _ in 1..line {
        ui.press("down")?;
    }
    for _ in 1..column {
        ui.press("right")?;
    }
    ui.expect_text_contains("doc.position", &format!("Ln {line}, Col {column}"))?;
    caret_point(ui)
}

/// Opens the editor's context menu at `point` and checks that the cursor
/// moved to `place`, such as `Ln 2, Col 30`, first.
fn right_click_text(ui: &mut Ui<'_>, point: (f32, f32), place: &str) -> Outcome {
    ui.right_click_at(point.0, point.1)?;
    ui.expect_present(EDITOR_MENU)?;
    ui.expect_text_contains("doc.position", place)
}

/// Moves away before asking the language command to act at the right-click.
fn ask_editor_context(ui: &mut Ui<'_>, point: (f32, f32), place: &str, item: &str) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-end")?;
    right_click_text(ui, point, place)?;
    choose_context(ui, EDITOR_MENU, item, &format!("language-server.{item}"))
}

fn context_menus(ui: &mut Ui<'_>) -> Outcome {
    let main = open_workspace_main(ui)?;
    project_context_menus(ui)?;
    test_results_context_menu(ui)?;
    language_server_context_menu(ui)?;
    let main_tab = format!("doc.tab.projects.source:{main}");
    ui.click(&main_tab)?;
    cut_copy_and_paste_by_context_menu(ui)?;
    language_commands_by_context_menu(ui, &main_tab)?;
    close_project_by_context_menu(ui)
}

/// With the workspace fixture open and its app target selected: tests the
/// package under the pointer, closes another package's menu with Escape,
/// builds that package from the menu the menu key opens, runs the app and
/// opens `Cargo.toml`.
fn project_context_menus(ui: &mut Ui<'_>) -> Outcome {
    ui.click(PROJECTS_TAB)?;
    ui.expect_selected(&project_node("target:app:bin:app"), true)?;
    ui.right_click(&project_node("unit:checks"))?;
    ui.expect_selected(&project_node("unit:checks"), true)?;
    ui.expect_present(PROJECT_MENU)?;
    expect_disabled(ui, PROJECT_MENU, "open", "not a file")?;
    for item in ["build", "test", "close-project"] {
        let node = ui.visible(&context_item(PROJECT_MENU, item))?;
        if let Some(reason) = node.disabled_reason {
            return Err(format!("`{item}` is disabled: {reason}"));
        }
    }
    ui.checkpoint("project-menu")?;
    choose_context(ui, PROJECT_MENU, "test", "projects.test")?;
    ui.expect_selected(TEST_RESULTS_TAB, true)?;
    expect_label(
        ui,
        TEST_RUN,
        "Test checks: failed (exit code 101); 1 passed, 1 failed",
    )?;
    ui.checkpoint("pointed-package-tested")?;

    ui.click(PROJECTS_TAB)?;
    ui.right_click(&project_node("unit:greeter"))?;
    ui.expect_present(PROJECT_MENU)?;
    let mark = ui.trace_mark()?;
    ui.press("escape")?;
    ui.expect_absent(PROJECT_MENU)?;
    ui.expect_trace(mark, &[("context_menu.closed", PROJECT_MENU)])?;
    ui.expect_no_trace(mark, "command.executed")?;
    ui.expect_selected(&project_node("unit:greeter"), true)?;
    let mark = ui.trace_mark()?;
    ui.press("menu")?;
    ui.expect_present(PROJECT_MENU)?;
    ui.expect_trace(mark, &[("ui.activate", "key.menu")])?;
    choose_context(ui, PROJECT_MENU, "build", "projects.build")?;
    ui.expect_selected(BUILD_OUTPUT_TAB, true)?;
    expect_task(ui, "Build greeter: succeeded")?;
    ui.checkpoint("selected-package-built")?;

    ui.click(PROJECTS_TAB)?;
    ui.right_click(&project_node("target:app:bin:app"))?;
    choose_context(ui, PROJECT_MENU, "run", "projects.run")?;
    expect_task(ui, "Run bin app: succeeded")?;
    expect_build_line(ui, "Hello, RetroWork!")?;

    browse_files(ui, ".")?;
    ui.right_click(&file_node("Cargo.toml"))?;
    choose_context(ui, FILES_MENU, "open", "projects.open-item")?;
    let (_, title) = selected_document(ui, "projects.source")?;
    if title != "Cargo.toml" {
        return Err(format!("expected Cargo.toml to open, got {title:?}"));
    }
    ui.expect_text_contains("doc.source", "[workspace]")?;
    ui.checkpoint("file-opened")
}

/// Reruns the failed test of the `checks` package from its Test Results
/// menu, then reruns the selected test from the menu Shift+F10 opens.
fn test_results_context_menu(ui: &mut Ui<'_>) -> Outcome {
    let failed = "FAILED  tests::answer_is_forty_two  checks/src/lib.rs:14:9";
    let rerun = "Test lib checks: failed (exit code 101); 0 passed, 1 failed";
    ui.click(TEST_RESULTS_TAB)?;
    let item = test_item(ui, failed)?;
    ui.right_click(&item)?;
    ui.expect_selected(&item, true)?;
    let mark = ui.trace_mark()?;
    choose_context(
        ui,
        TEST_MENU,
        "rerun-failed-tests",
        "projects.rerun-failed-tests",
    )?;
    ui.expect_trace(
        mark,
        &[("task.started", "-- tests::answer_is_forty_two --exact")],
    )?;
    expect_label(ui, TEST_RUN, rerun)?;

    let item = test_item(ui, failed)?;
    ui.click(&item)?;
    ui.expect_selected(&item, true)?;
    let mark = ui.trace_mark()?;
    ui.press("shift-f10")?;
    ui.expect_present(TEST_MENU)?;
    ui.checkpoint("test-menu-by-keyboard")?;
    choose_context(ui, TEST_MENU, "rerun-tests", "projects.rerun-tests")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.shift-f10"),
            ("task.started", "-- tests::answer_is_forty_two --exact"),
        ],
    )?;
    expect_label(ui, TEST_RUN, rerun)
}

/// Restarts rust-analyzer from the menu of its row in Language Servers.
fn language_server_context_menu(ui: &mut Ui<'_>) -> Outcome {
    let menu = "context.list.language-server.servers";
    ui.click(LANGUAGE_SERVERS_TAB)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "1", "0")
    })?;
    // A click selects the row, whose menu the Menu key then opens.
    ui.click(LANGUAGE_SERVER_ROW)?;
    ui.expect_selected(LANGUAGE_SERVER_ROW, true)?;
    let mark = ui.trace_mark()?;
    ui.press("menu")?;
    ui.expect_present(menu)?;
    ui.press("escape")?;
    ui.expect_absent(menu)?;
    ui.expect_trace(
        mark,
        &[("ui.activate", "key.menu"), ("context_menu.closed", menu)],
    )?;
    ui.expect_no_trace(mark, "command.executed")?;
    ui.right_click(LANGUAGE_SERVER_ROW)?;
    ui.expect_present(menu)?;
    choose_context(ui, menu, "restart-server", "language-server.restart-server")?;
    ui.expect_text_contains("status.message", "Restarting rust-analyzer for ")?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "1", "1")
    })?;
    ui.checkpoint("server-restarted")
}

/// In the workspace's `main.rs`: copies the selected `main` from the menu
/// of a right-click inside the selection, pastes it where another
/// right-click puts the cursor, and cuts it again from the menu Shift+F10
/// opens. The menu key opens the editor's menu, and Escape closes it
/// without running anything and gives the keyboard back to the editor.
pub fn cut_copy_and_paste_by_context_menu(ui: &mut Ui<'_>) -> Outcome {
    ui.click("doc.source")?;
    let start = caret_at(ui, 1, 4)?;
    for _ in 0..4 {
        ui.press("shift-right")?;
    }
    ui.expect_text("doc.selection", "main")?;
    let end = caret_point(ui)?;
    let inside = ((start.0 + end.0) / 2., start.1);
    ui.right_click_at(inside.0, inside.1)?;
    ui.expect_present(EDITOR_MENU)?;
    ui.expect_text("doc.selection", "main")?;
    ui.checkpoint("editor-menu")?;
    choose_context(ui, EDITOR_MENU, "copy", "editor.copy")?;
    ui.expect_focused("doc.source")?;

    let line_end = caret_at(ui, 3, 2)?;
    ui.press("ctrl-home")?;
    right_click_text(ui, line_end, "Ln 3, Col 2")?;
    // With nothing selected there is nothing to cut or copy.
    for item in ["cut", "copy"] {
        expect_disabled(
            ui,
            EDITOR_MENU,
            item,
            "Select the text to cut or copy first",
        )?;
    }
    let paste = ui.visible(&context_item(EDITOR_MENU, "paste"))?;
    if let Some(reason) = paste.disabled_reason {
        return Err(format!("Paste is disabled: {reason}"));
    }
    choose_context(ui, EDITOR_MENU, "paste", "editor.paste")?;
    ui.expect_text("doc.source", "}main")?;
    ui.checkpoint("pasted-at-pointer")?;

    for _ in 0..4 {
        ui.press("shift-left")?;
    }
    ui.expect_text("doc.selection", "main")?;
    let mark = ui.trace_mark()?;
    ui.press("shift-f10")?;
    ui.expect_present(EDITOR_MENU)?;
    choose_context(ui, EDITOR_MENU, "cut", "editor.cut")?;
    ui.expect_trace(mark, &[("ui.activate", "key.shift-f10")])?;
    ui.expect_text("doc.source", "}")?;
    ui.expect_text("doc.selection", "")?;

    let mark = ui.trace_mark()?;
    ui.press("menu")?;
    ui.expect_present(EDITOR_MENU)?;
    ui.press("escape")?;
    ui.expect_absent(EDITOR_MENU)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.menu"),
            ("context_menu.closed", EDITOR_MENU),
        ],
    )?;
    ui.expect_no_trace(mark, "command.executed")?;
    ui.expect_focused("doc.source")?;
    ui.expect_text("doc.source", "}")
}

/// Runs every Go and Code command from the menu of a right-click on the
/// name it is about, after moving the cursor elsewhere, in the workspace's
/// `main.rs`, whose tab is `main_tab`, once rust-analyzer is ready.
fn language_commands_by_context_menu(ui: &mut Ui<'_>, main_tab: &str) -> Outcome {
    ui.click("doc.source")?;
    // `greeting` in `greeter::greeting("RetroWork")`, inside the parentheses,
    // and `main`.
    let greeting = caret_at(ui, 2, 30)?;
    let argument = caret_at(ui, 2, 38)?;
    let main = caret_at(ui, 1, 4)?;
    let module = caret_at(ui, 2, 22)?;
    until_answered(
        ui,
        |ui| ask_editor_context(ui, greeting, "Ln 2, Col 30", "definition"),
        in_greeter,
    )?;
    ui.checkpoint("definition-by-context-menu")?;
    ui.click(main_tab)?;
    let call = |cells: &str| {
        cells.starts_with("greeting\treference\t") && cells.ends_with("app/src/main.rs:2:29")
    };
    until_answered(
        ui,
        |ui| ask_editor_context(ui, greeting, "Ln 2, Col 30", "references"),
        |snapshot| has_row(snapshot, NAVIGATION_ROW, call),
    )?;
    let symbol = |cells: &str| cells == "main\tFunction\tapp/src/main.rs:1:4";
    until_answered(
        ui,
        |ui| ask_editor_context(ui, main, "Ln 1, Col 4", "symbols"),
        |snapshot| has_row(snapshot, NAVIGATION_ROW, symbol),
    )?;
    ui.checkpoint("navigation-by-context-menu")?;

    ui.click(ASSISTANCE_TAB)?;
    let documented = |snapshot: &UiSnapshot| {
        assistance(snapshot).first() == Some(&"Documentation for `greeting`")
    };
    until_answered(
        ui,
        |ui| ask_editor_context(ui, greeting, "Ln 2, Col 30", "documentation"),
        documented,
    )?;
    // Inside a selection of `greeter::greeting` the caret stays at its end,
    // after `greeting`; the right-click on `greeter` is what the command
    // asks about, and the selection stays.
    let in_selection = |ui: &mut Ui<'_>| {
        ui.click("doc.source")?;
        caret_at(ui, 2, 20)?;
        for _ in 0.."greeter::greeting".len() {
            ui.press("shift-right")?;
        }
        ui.expect_text("doc.selection", "greeter::greeting")?;
        right_click_text(ui, module, "Ln 2, Col 37")?;
        ui.expect_text("doc.selection", "greeter::greeting")?;
        choose_context(
            ui,
            EDITOR_MENU,
            "documentation",
            "language-server.documentation",
        )
    };
    let about_module = |snapshot: &UiSnapshot| {
        (assistance(snapshot).first()).is_some_and(|line| line.ends_with(" for `greeter`"))
    };
    until_answered(ui, in_selection, about_module)?;
    ui.checkpoint("clicked-word-inside-selection")?;
    let signed = |snapshot: &UiSnapshot| assistance(snapshot).first() == Some(&"Signature help");
    until_answered(
        ui,
        |ui| ask_editor_context(ui, argument, "Ln 2, Col 38", "signature"),
        signed,
    )?;
    let template = |line: &str| line.starts_with("Generate a documentation template");
    until_answered(
        ui,
        |ui| ask_editor_context(ui, main, "Ln 1, Col 4", "code-actions"),
        |snapshot| visible_source_choice(snapshot, template).is_some(),
    )?;
    ui.checkpoint("assistance-by-context-menu")?;

    complete_by_context_menu(ui)?;

    // A local variable typed after the opening brace of `main` is renamed,
    // and the rename taken back.
    ui.click("doc.source")?;
    caret_at(ui, 1, 12)?;
    ui.press("enter")?;
    ui.type_text("let name = 1;")?;
    let name = caret_at(ui, 2, 10)?;
    let renamed =
        |snapshot: &UiSnapshot| assistance(snapshot).first() == Some(&"Renamed `name` in 1 file");
    let rename = |ui: &mut Ui<'_>| {
        ask_editor_context(ui, name, "Ln 2, Col 10", "rename")?;
        ui.expect_focused(ASSISTANCE_INPUT)?;
        ui.press("ctrl-a")?;
        ui.type_text("who")?;
        ui.press("enter")
    };
    until_answered(ui, rename, renamed)?;
    ui.click("doc.source")?;
    caret_at(ui, 2, 1)?;
    ui.expect_text_contains("doc.source", "let who = 1;")?;
    ui.press("ctrl-end")?;
    right_click_text(ui, name, "Ln 2, Col 10")?;
    choose_context(ui, EDITOR_MENU, "undo-edit", "language-server.undo-edit")?;
    ui.expect_text_contains("doc.source", "let name = 1;")?;
    ui.checkpoint("rename-undone-by-context-menu")
}

/// Opens completion at the right-clicked prefix, then removes the test line.
pub fn complete_by_context_menu(ui: &mut Ui<'_>) -> Outcome {
    ui.click("doc.source")?;
    caret_at(ui, 2, 1)?;
    ui.press("end")?;
    ui.press("enter")?;
    ui.type_text("greeter::gre")?;
    let typed = caret_point(ui)?;
    until_answered(
        ui,
        |ui| ask_editor_context(ui, typed, "Ln 3, Col 17", "complete"),
        greeting_completion,
    )?;
    expect_line_without(ui, "greeting")?;
    ui.click("doc.source")?;
    ui.expect_absent(SOURCE_CHOICES)?;
    caret_at(ui, 3, 1)?;
    ui.press("ctrl-e")?;
    ui.expect_text_contains("doc.source", "}")
}

/// Closes the project from the menu of its root node.
fn close_project_by_context_menu(ui: &mut Ui<'_>) -> Outcome {
    ui.click(PROJECTS_TAB)?;
    ui.right_click(&project_node("project"))?;
    ui.expect_selected(&project_node("project"), true)?;
    choose_context(ui, PROJECT_MENU, "close-project", "projects.close")?;
    ui.expect_text(
        "view.projects.tree.empty",
        "Use File > Open Folder to start.",
    )?;
    ui.checkpoint("project-closed")
}
