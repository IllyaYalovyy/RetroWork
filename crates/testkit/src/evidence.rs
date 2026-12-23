//! The evidence of a full gate run: which files it must hold, and which of
//! them are copied out of the reusable `target` directory for review.
//!
//! The native report names what each scenario saved. For each scenario in
//! [`SUBJECTS`], the scenario must have passed, the checkpoints reviewers
//! inspect must be among those named, and every named checkpoint screenshot
//! must exist with its state snapshot and event trace. A scenario that
//! restarts the application names its checkpoints with the instance first,
//! such as `second-01-restored.png`. Its dropped-input negative control must
//! have been detected and have saved its `after` checkpoint, whose number
//! depends on the screenshots taken before it. The line-coverage summary must
//! exist.
//!
//! Only the scenarios in [`UNDER_REVIEW`] have their files exported, together
//! with other screenshots and records they name when those exist, such as the
//! system file chooser's screenshot, the whole run's event trace and the state
//! file each instance left. The report and the coverage summary are always
//! exported. A file with the same bytes as one already exported is not copied
//! again. Files already in the export directory that the export does not
//! overwrite count toward its budget, and an export that would leave the
//! directory over [`MAX_FILES`] or [`MAX_BYTES`] is refused before anything
//! is copied. The export directory may hold only regular files; an export
//! into one holding a directory, a symbolic link or another kind of entry is
//! refused before anything is copied. The list under review may be empty,
//! leaving only the report and the summary.

use std::{
    fmt,
    fs::{self, File},
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
};

use serde_json::Value;

/// A scenario whose evidence is required, with its negative control.
pub struct Subject {
    pub scenario: &'static str,
    /// Its negative control with dropped keyboard or pointer input.
    pub control: &'static str,
    /// The checkpoints that reviewers inspect, without their number.
    pub checkpoints: &'static [&'static str],
    /// Starts the names of its exported files.
    pub prefix: &'static str,
}

/// The scenarios whose evidence is required.
pub const SUBJECTS: &[Subject] = &[
    Subject {
        scenario: crate::scenarios::OPEN_CARGO_CHECKOUT,
        control: crate::scenarios::DROPPED_OPEN_CARGO_CHECKOUT,
        checkpoints: &[
            "picker-cancelled",
            "member-source",
            "configured-project",
            "focused-with-broken-manifest",
            "reopened-with-shared-name",
            "open-project-invalid-metadata",
            "failed-discovery-with-editor",
            "discovery-retried",
        ],
        prefix: "open-cargo-checkout",
    },
    Subject {
        scenario: crate::scenarios::OPEN_FOLDER,
        control: crate::scenarios::DROPPED_OPEN_FOLDER,
        checkpoints: &[
            "palette",
            "file-menu",
            "fresh-plain-folder",
            "fresh-ninja-folder",
            "already-open",
            "open-project-invalid-metadata",
            "open-project-unreadable-metadata",
            "invalid-metadata",
            "retry-offered",
            "metadata-repaired",
        ],
        prefix: "open-folder",
    },
    Subject {
        scenario: crate::scenarios::PROJECT_ROW_ICONS,
        control: crate::scenarios::DROPPED_ROW_ICONS,
        checkpoints: &[
            "changes-icons",
            "project-and-module-icons",
            "active-project-and-warning",
            "finder-file-icon",
            "finder-generated-icon",
            "search-result-icons",
        ],
        prefix: "project-row-icons",
    },
    Subject {
        scenario: crate::scenarios::TEST_COVERAGE,
        control: crate::scenarios::DROPPED_COVERAGE,
        checkpoints: &[
            "coverage-summary-and-gutter",
            "uncovered-navigation",
            "edited-file-stale",
            "cancel-keeps-last-report",
            "run-configuration-retry",
            "coverage-cleared",
        ],
        prefix: "cargo-test-coverage",
    },
    Subject {
        scenario: crate::scenarios::EXTERNAL_TERMINAL,
        control: crate::scenarios::DROPPED_TERMINAL,
        checkpoints: &[
            "terminal-project-menu",
            "terminal-directory-context",
            "terminal-palette",
            "terminal-root-context",
            "terminal-sessions-running",
        ],
        prefix: "external-terminal",
    },
    Subject {
        scenario: crate::scenarios::CARGO_ACTIONS,
        control: crate::scenarios::DROPPED_CARGO_CHECK,
        checkpoints: &[
            "cargo-run-menu",
            "check-problem",
            "clippy-problem",
            "documentation-command",
            "open-generated-documentation",
            "cargo-project-context",
            "check-stopped",
            "check-retried",
        ],
        prefix: "cargo-project-actions",
    },
    Subject {
        scenario: crate::scenarios::CARGO_DEPENDENCY_CHANGES,
        control: crate::scenarios::DROPPED_DEPENDENCY_CONFIRM,
        checkpoints: &[
            "add-command-preview",
            "dirty-manifest-blocked",
            "normal-dependency-added",
            "all-dependency-kinds",
            "dirty-sibling-alias-blocked",
            "updated-1.1.0",
            "updated-1.2.0",
            "cargo-remove-error",
            "dependencies-removed",
        ],
        prefix: "cargo-dependency-changes",
    },
    Subject {
        scenario: crate::scenarios::CARGO_DEPENDENCIES,
        control: crate::scenarios::DROPPED_DEPENDENCIES,
        checkpoints: &[
            "dependencies-offline-warning",
            "dependencies-reloaded",
            "dependency-continuation",
            "transitive-git-dependency",
            "dependency-definition",
            "definition-within-checkout",
            "checkout-documentation",
            "checkout-references",
            "checkout-read-only",
            "checkout-excluded-from-finder",
            "checkout-included-on-request",
            "shared-checkout-source",
        ],
        prefix: "cargo-dependency-browser",
    },
    Subject {
        scenario: crate::scenarios::CARGO_CREATION,
        control: crate::scenarios::DROPPED_CARGO_CREATION,
        checkpoints: &[
            "project-form",
            "binary-opened",
            "cargo-error",
            "workspace-member",
            "workspace-exclusion",
        ],
        prefix: "create-cargo-projects",
    },
    Subject {
        scenario: crate::scenarios::INSTALLED_APP,
        control: crate::scenarios::DROPPED_ABOUT,
        checkpoints: &[
            "bundled-plugin-output",
            "installed-modules",
            "about-build",
            "plugin-output",
        ],
        prefix: "installed-application",
    },
    Subject {
        scenario: crate::scenarios::SOURCE_TESTS,
        control: crate::scenarios::WRONG_SOURCE_TEST,
        checkpoints: &[
            "test-gutter-menu",
            "unit-failure-opened",
            "unit-rerun-passed",
            "incompatible-run-configuration",
            "configured-integration-passed",
            "configured-test-debugging",
            "returned-error-opened",
            "parallel-captured-results",
            "parallel-uncaptured-incomplete",
            "parallel-uncaptured-raw",
        ],
        prefix: "source-tests",
    },
    Subject {
        scenario: crate::scenarios::DEBUG_TEST_ATTACH,
        control: crate::scenarios::DROPPED_ATTACH,
        checkpoints: &[
            "debug-test-cancelled",
            "debug-test-run-menu",
            "debug-test-result",
            "debug-test-cursor",
            "filtered-process",
            "attach-denied",
            "attached",
            "detached",
        ],
        prefix: "debug-test-and-attach",
    },
    Subject {
        scenario: crate::scenarios::DEBUG_RUST,
        control: crate::scenarios::DROPPED_DEBUG_FRAME,
        checkpoints: &[
            "debug-threads",
            "debug-stack-end",
            "debug-enum",
            "debug-map",
            "debug-variables",
            "debug-watch-error",
            "debug-console",
            "debug-breakpoint-options",
            "debug-stack",
            "debug-watch-refreshed",
            "debug-session-ended",
        ],
        prefix: "debug-rust",
    },
    Subject {
        scenario: crate::scenarios::GUTTER_MARKS,
        control: crate::scenarios::DROPPED_GUTTER_CLICK,
        checkpoints: &[
            "marked",
            "moved-after-edit",
            "cleared-after-undo",
            "restored-after-separate-pastes",
        ],
        prefix: "source-gutter-marks",
    },
    Subject {
        scenario: crate::scenarios::WORKSPACE_EDIT_RECOVERY,
        control: crate::scenarios::DROPPED_EDIT_RECOVERY,
        checkpoints: &[
            "edit-preview",
            "first-disk-write",
            "rolled-back",
            "conflict",
            "second-restart",
        ],
        prefix: "workspace-edit-recovery",
    },
    Subject {
        scenario: crate::scenarios::EVERYDAY_RUST,
        control: crate::scenarios::DROPPED_EVERYDAY_RENAME,
        checkpoints: &[
            "ordinary-startup",
            "default-projects",
            "dependency-definition",
            "back-to-app",
            "compiler-error-range",
            "build-source-errors",
            "diagnostic-inspected",
            "diagnostic-dismissed",
            "tool-failure-output",
            "tool-failure-problems",
            "cargo-tool-failed",
            "cargo-retry-offered",
            "cargo-retried",
            "module-opened",
            "completion-filtered",
            "import-completed",
            "assertion-extracted",
            "rename-preview",
            "rename-applied",
            "rename-undone",
            "formatted-dirty-module",
            "test-save-question",
            "edited-test-failed",
            "failure-from-edited-source",
            "diagnostic-repair",
            "repaired-test-passed",
            "workspace-analyzer-killed",
            "workspace-analyzer-restarted",
            "workspace-tool-missing",
            "invalid-workspace-manifest",
            "workspace-built",
            "generated-integration-test-passed",
            "workspace-breakpoint",
            "workspace-text-search",
            "workspace-diff-reviewed",
            "workspace-committed",
            "workspace-session-restored",
            "workspace-unsaved-before-interruption",
            "recovery-offered",
            "recovery-restored",
        ],
        prefix: "everyday-rust",
    },
    Subject {
        scenario: crate::scenarios::CURSOR_RUN,
        control: crate::scenarios::DROPPED_RERUN_SHORTCUT,
        checkpoints: &[
            "cursor-menu-disabled",
            "cursor-test-function",
            "cursor-test-module",
            "cursor-main",
            "rerun-failed-selection",
            "rerun-original-context",
            "rerun-original-result",
        ],
        prefix: "cursor-run",
    },
    Subject {
        scenario: crate::scenarios::SOURCE_FILES,
        control: crate::scenarios::DROPPED_FILE_RENAME,
        checkpoints: &[
            "empty-module",
            "module-definition",
            "collision-preserved",
            "rename-dialog",
            "renamed-dirty-tab",
            "moved-module-definition",
            "final",
        ],
        prefix: "source-files",
    },
    Subject {
        scenario: crate::scenarios::PROJECT_REFRESH,
        control: crate::scenarios::DROPPED_PROJECT_RELOAD,
        checkpoints: &[
            "reload-menu",
            "manual-reload",
            "renamed-source",
            "unhealthy",
            "recovered",
            "workspace-inputs",
        ],
        prefix: "project-refresh",
    },
    Subject {
        scenario: crate::scenarios::RUST_FORMATTING,
        control: crate::scenarios::DROPPED_FORMAT_SHORTCUT,
        checkpoints: &[
            "code-menu",
            "shortcut-formatted",
            "selection-formatted",
            "imports-organized",
            "format-on-save-enabled",
            "formatted-on-save",
            "missing-rustfmt",
        ],
        prefix: "rust-formatting",
    },
    Subject {
        scenario: "rust-analyzer-diagnostics-and-navigation",
        control: "dropped-keyboard-navigating-rust",
        checkpoints: &[
            "diagnostic-underlined",
            "problem-listed",
            "problem-opened",
            "definition-opened",
            "unsaved-reference-opened",
            "references-listed",
            "outdated-result-refused",
            "symbol-opened",
            "navigation-on-the-right",
            "problems-on-the-right",
            "final",
        ],
        prefix: "rust-navigation",
    },
    Subject {
        scenario: crate::scenarios::RUST_DEFINITION,
        control: crate::scenarios::DROPPED_DEFINITION_CONTROL,
        checkpoints: &[
            "plain-selection",
            "shadowed-binding",
            "definition-affordance",
            "method-definition",
            "definition-back",
            "definition-forward",
            "definition-unavailable",
            "definition-rebound",
        ],
        prefix: "rust-definition",
    },
    Subject {
        scenario: crate::scenarios::RUST_SEMANTIC_HIGHLIGHTING,
        control: crate::scenarios::DROPPED_SEMANTIC_SETTING,
        checkpoints: &[
            "light-semantic",
            "light-syntax",
            "dark-syntax",
            "dark-semantic",
        ],
        prefix: "rust-semantic",
    },
    Subject {
        scenario: crate::scenarios::LANGUAGE_EDIT_PREVIEW,
        control: "dropped-pointer-applying-language-edit",
        checkpoints: &[
            "preview",
            "file-collapsed",
            "file-expanded",
            "last-file",
            "cancelled",
            "applied",
            "undone",
            "final",
        ],
        prefix: "language-edit-preview",
    },
    Subject {
        scenario: "rust-analyzer-assistance",
        control: "dropped-keyboard-assisting-rust",
        checkpoints: &[
            "documentation-shown",
            "signature-shown",
            "rename-applied",
            "rename-undone",
            "code-actions-listed",
            "unnamed-parameters-title",
            "code-action-applied",
            "typing-asks-nothing",
            "completions-listed",
            "completion-prefix-extended",
            "completion-prefix-shortened",
            "completion-over-selection",
            "completion-applied",
            "final",
        ],
        prefix: "rust-assistance",
    },
    Subject {
        scenario: crate::scenarios::RUST_COMPLETION_IMPORT,
        control: crate::scenarios::DROPPED_COMPLETION_PICK,
        checkpoints: &[
            "unsaved-dependency",
            "import-offered",
            "list-dismissed",
            "keyboard-import-applied",
            "import-applied",
            "import-source",
            "import-undone",
            "final",
        ],
        prefix: "rust-completion-import",
    },
    Subject {
        scenario: crate::scenarios::RUST_EXTRACT_FUNCTION,
        control: crate::scenarios::DROPPED_EXTRACT_SHORTCUT,
        checkpoints: &[
            "statements-selected",
            "extract-offered",
            "function-extracted",
            "source-restored",
            "final",
        ],
        prefix: "rust-extract-function",
    },
    Subject {
        scenario: crate::scenarios::RUST_MISSING_ITEMS,
        control: crate::scenarios::DROPPED_MATCH_ACTION,
        checkpoints: &[
            "trait-actions",
            "actions-dismissed",
            "trait-preview",
            "trait-applied",
            "trait-undone",
            "match-actions",
            "match-preview",
            "match-applied",
            "match-undone",
            "cargo-checked",
            "final",
        ],
        prefix: "rust-missing-items",
    },
    Subject {
        scenario: "rust-analyzer-lifecycle",
        control: "dropped-pointer-restarting-rust-analyzer",
        checkpoints: &[
            "rust-analyzer-ready",
            "rust-analyzer-restarted",
            "workspace-server-stopped",
            "final",
        ],
        prefix: "rust-workspace",
    },
    Subject {
        scenario: crate::scenarios::RUST_POLICY,
        control: "dropped-pointer-opening-rust-policy",
        checkpoints: &[
            "consent",
            "analysis-enabled",
            "save-mode-restarted",
            "compiler-problem",
            "clippy-problem",
            "final",
        ],
        prefix: "rust-policy",
    },
    Subject {
        scenario: crate::scenarios::GIT_REVIEW,
        control: crate::scenarios::DROPPED_GIT_REVIEW,
        checkpoints: &[
            "grouped-changes",
            "changes-deleted",
            "head-addition",
            "reverted-hunk",
            "append-revealed",
            "base-selection",
            "index-gutter",
            "project-deleted",
            "saved-edit",
            "ordinary-gutter",
            "dock-tab-navigation",
            "staged-hunk",
            "confirm-discard-hunk",
            "commit-hook-failed",
            "commit-created",
            "commit-amended",
        ],
        prefix: "git-review",
    },
    Subject {
        scenario: crate::scenarios::GIT_MARKS,
        control: crate::scenarios::DROPPED_MARKED_EDIT,
        checkpoints: &[
            "marks-before-typing",
            "marks-after-typing",
            "marks-after-insertion",
            "marks-after-deletion",
            "marks-after-tab-changes",
        ],
        prefix: "git-marks",
    },
    Subject {
        scenario: crate::scenarios::GIT_SYNC,
        control: crate::scenarios::DROPPED_BRANCH_PICKER,
        checkpoints: &[
            "branch-menu",
            "unsaved-switch-refused",
            "rejected-push",
            "missing-upstream",
            "ignored-pull-refused",
            "pulled-source",
            "filtered-remote",
            "new-branch-dismissed",
            "cancelled-push",
            "diverged-pull",
            "merge-in-progress",
            "rebase-in-progress",
            "rebase-continued",
        ],
        prefix: "git-sync",
    },
    Subject {
        scenario: crate::scenarios::PROJECT_TEXT_SEARCH,
        control: crate::scenarios::DROPPED_PROJECT_SEARCH,
        checkpoints: &[
            "search-projects-opened",
            "first-search-hit",
            "unsaved-match",
            "jumped-to-match",
            "all-projects",
            "oversized-paste",
            "retained-query",
            "stopped-search",
            "project-closed",
        ],
        prefix: "project-text-search",
    },
    Subject {
        scenario: crate::scenarios::PROJECT_REPLACEMENT,
        control: crate::scenarios::DROPPED_PROJECT_REPLACEMENT,
        checkpoints: &[
            "preview",
            "cancelled",
            "scope-changed",
            "selected",
            "applied",
            "undone",
            "preflight-responsive",
            "open-file-skipped",
        ],
        prefix: "project-replacement",
    },
    Subject {
        scenario: "file-finder-search-and-open",
        control: "dropped-keyboard-finding-files",
        checkpoints: &[
            "duplicate-names-by-project",
            "opened-by-enter",
            "generated-included",
            "opened-by-menu",
            "shared-documents-and-refresh",
            "final",
        ],
        prefix: "file-finder",
    },
    Subject {
        scenario: "file-finder-live-changes",
        control: "dropped-keyboard-with-live-file-changes",
        checkpoints: &[
            "created-file-listed",
            "renamed-and-deleted-files",
            "new-ignore-rule",
            "project-closed",
        ],
        prefix: "file-finder-live-changes",
    },
    Subject {
        scenario: crate::scenarios::CARGO_EDITOR_TEST,
        control: crate::scenarios::DROPPED_LAUNCH_CONFIRMATION,
        checkpoints: &[
            "save-question",
            "cancelled",
            "source-save-question",
            "edited-test-failed",
            "repaired-test-passed",
        ],
        prefix: "cargo-editor-test",
    },
    Subject {
        scenario: "cargo-configuration-and-test-results",
        control: "dropped-pointer-configuring-cargo",
        checkpoints: &[
            "configurations",
            "test-failed",
            "failure-opened",
            "failed-test-rerun",
            "configured",
            "run-menu-choices",
            "configured-tests-passed",
            "argument-input",
            "run-configuration",
            "arguments-reached-program",
            "renamed-duplicated-deleted",
            "test-run-stopped",
            "final",
        ],
        prefix: "cargo-tests",
    },
    Subject {
        scenario: "configurations-dialog-controls",
        control: "dropped-keyboard-configuring-builds",
        checkpoints: &[
            "dialog-open",
            "build-configurations-managed",
            "build-configuration-edited",
            "run-configuration-edited",
            "machine-environment-reached-program",
            "deletion-refused",
            "final",
        ],
        prefix: "configurations-dialog",
    },
    Subject {
        scenario: "rust-analysis-follows-build-configuration",
        control: "dropped-pointer-reconfiguring-rust",
        checkpoints: &[
            "reconfigured-for-release",
            "reconfigured-for-debug",
            "final",
        ],
        prefix: "rust-configuration",
    },
    Subject {
        scenario: crate::scenarios::KEYBOARD_SHORTCUTS,
        control: crate::scenarios::DROPPED_SHORTCUT,
        checkpoints: &[
            "searched-defaults",
            "live-conflict",
            "effective-menu",
            "final",
        ],
        prefix: "keyboard-shortcuts",
    },
    Subject {
        scenario: "settings-precedence-and-live-reload",
        control: "dropped-typing-editing-settings",
        checkpoints: &[
            "settings-listed",
            "settings-filtered",
            "user-value-applied",
            "project-value-applied",
            "find-file-limited",
            "invalid-file-rejected",
            "restart-pending",
            "active-project-followed",
            "final",
        ],
        prefix: "settings",
    },
    Subject {
        scenario: "editor-and-appearance-settings",
        control: "dropped-keyboard-indenting-and-theming",
        checkpoints: &[
            "settings-listed",
            "default-indentation",
            "light-syntax-and-diagnostics",
            "dark-syntax-and-diagnostics",
            "dark-settings",
            "editorconfig-indentation",
            "rustfmt-indentation",
            "system-theme",
            "invalid-theme-refused",
            "final",
        ],
        prefix: "appearance",
    },
    Subject {
        scenario: "find-replace-and-go-to-line",
        control: "dropped-keyboard-finding-and-replacing",
        checkpoints: &[
            "found-text",
            "regular-expression-found",
            "invalid-expression-reported",
            "replaced-all",
            "go-to-line-refused",
            "final",
        ],
        prefix: "find-replace",
    },
    Subject {
        scenario: "line-editing-and-brackets",
        control: "dropped-keyboard-editing-lines",
        checkpoints: &[
            "indented-and-commented",
            "lines-moved",
            "lines-duplicated-and-deleted",
            "brackets-matched",
            "comment-refused-without-token",
            "final",
        ],
        prefix: "line-editing",
    },
    Subject {
        scenario: crate::scenarios::SAMPLE_LANGUAGE,
        control: crate::scenarios::DROPPED_SAMPLE_COMMENT,
        checkpoints: &["script-paired", "script-commented", "final"],
        prefix: "sample-language",
    },
    Subject {
        scenario: "dock-layout-controls",
        control: "dropped-pointer-resizing-docks",
        checkpoints: &[
            "docks-at-default-size",
            "docks-resized",
            "last-bottom-tab-reached",
            "docks-at-their-limits",
            "left-dock-hidden",
            "both-docks-hidden",
            "layout-reset",
            "final",
        ],
        prefix: "docks",
    },
    Subject {
        scenario: crate::scenarios::SIDE_PANES,
        control: crate::scenarios::DROPPED_PANE_DIVIDER,
        checkpoints: &[
            "default-panes",
            "changes-above-outline",
            "outline-hidden",
            "right-pane-submenu",
            "problems-on-the-right",
            "output-on-the-right",
            "before-reset",
            "panes-reset",
        ],
        prefix: "side-panes",
    },
    Subject {
        scenario: crate::scenarios::FOLLOW_FILE,
        control: crate::scenarios::DROPPED_FOLLOWED_TAB,
        checkpoints: &[
            "closed-modules-revealed",
            "same-name-in-the-other-project",
            "after-quick-tab-changes",
            "files-view",
            "returned-to-scrolled-view",
            "clean-file-in-changes",
            "changed-file-in-changes",
            "definition-revealed",
            "inactive-module-revealed",
            "problem-revealed",
            "cancelled-fix-revealed",
            "created-module-revealed",
            "rejected-undo",
        ],
        prefix: "follow-active-file",
    },
    Subject {
        scenario: "session-restore-across-restart",
        control: "dropped-pointer-reopening-a-recent-project",
        checkpoints: &[
            "before-exit",
            "restored",
            "recent-projects",
            "empty-start",
            "recent-project-in-empty-start",
        ],
        prefix: "session-restore",
    },
    Subject {
        scenario: "context-menus",
        control: "misaimed-pointer-in-context-menus",
        checkpoints: &[
            "project-menu",
            "pointed-package-tested",
            "selected-package-built",
            "file-opened",
            "test-menu-by-keyboard",
            "server-restarted",
            "editor-menu",
            "pasted-at-pointer",
            "definition-by-context-menu",
            "navigation-by-context-menu",
            "assistance-by-context-menu",
            "clicked-word-inside-selection",
            "rename-undone-by-context-menu",
            "project-closed",
            "final",
        ],
        prefix: "context-menus",
    },
    Subject {
        scenario: "command-palette",
        control: "misaimed-pointer-in-the-command-palette",
        checkpoints: &[
            "unavailable-close-menu",
            "reopened-by-shortcut",
            "unavailable-macro-palette",
            "empty-output-palette",
            "empty-output-shortcut",
            "close-project-blocked",
            "close-project-ready",
            "all-commands",
            "fuzzy-filtered",
            "ran-in-the-editor",
            "opened-by-menu",
            "unavailable-command",
            "log-command-refused",
            "unavailable-finder-menu",
            "pasted-at-the-cursor",
            "command-took-the-focus",
            "no-match",
            "unavailable-process-command",
            "final",
        ],
        prefix: "command-palette",
    },
    Subject {
        scenario: "navigation-history",
        control: "dropped-keyboard-walking-history",
        checkpoints: &[
            "go-menu-without-forward",
            "back-by-shortcut",
            "forward-by-menu",
            "reopened-and-clamped",
            "removed-file-skipped",
            "go-menu-without-back",
            "final",
        ],
        prefix: "navigation-history",
    },
    Subject {
        scenario: "save-as-overwrite",
        control: "misdirected-pointer-to-cancel",
        checkpoints: &[
            "replace-asked",
            "replace-refused",
            "replaced",
            "changed-target-kept",
            "open-target-refused",
            "final",
        ],
        prefix: "save-as-overwrite",
    },
    Subject {
        scenario: crate::scenarios::PROJECT_TOOLCHAIN,
        control: crate::scenarios::DROPPED_TOOLCHAIN_HEALTH,
        checkpoints: &[
            "selection-and-missing-component",
            "pinned-build-and-analysis",
            "cargo-command",
            "analyzer-command",
            "updated-toolchain",
        ],
        prefix: "project-rust-toolchain",
    },
    Subject {
        scenario: crate::scenarios::LANGUAGE_HEALTH,
        control: "dropped-pointer-opening-language-server-log",
        checkpoints: &[
            "analysis-loading",
            "project-server-log",
            "analysis-failed",
            "analysis-restarted",
            "discovery-failed",
            "build-failed",
            "build-retried",
            "workspace-lookup-failed",
            "workspace-lookup-repeated",
            "workspace-lookup-retried",
            "final",
        ],
        prefix: "project-health",
    },
    Subject {
        scenario: crate::scenarios::RUST_SYMBOL_NAVIGATION,
        control: "dropped-keyboard-searching-rust-symbols",
        checkpoints: &[
            "workspace-symbols-live",
            "type-definition-opened",
            "declaration-opened",
            "implementations-listed",
            "call-hierarchy-listed",
            "go-navigation-menu",
            "workspace-symbol-opened",
            "final",
        ],
        prefix: "rust-symbol-navigation",
    },
    Subject {
        scenario: crate::scenarios::RUST_MODULE_TREE,
        control: crate::scenarios::MISAIMED_MODULE_TREE,
        checkpoints: &[
            "projects-default",
            "scoped-cargo-run",
            "files-workspace",
            "files-first-diagnostic",
            "collapsed-crate-from-files",
            "path-module-declaration",
            "crate-diagnostic",
            "files-diagnostic",
            "binary-module-opened",
            "library-module-hierarchy",
            "inactive-module-declaration",
            "inactive-external-child",
            "continued-module-tree",
            "modules-after-unsaved-edit",
        ],
        prefix: "rust-module-tree",
    },
    Subject {
        scenario: crate::scenarios::MODULE_RECOVERY,
        control: crate::scenarios::DROPPED_MODULE_RETRY,
        checkpoints: &[
            "worker-missing",
            "source-error-beside-explanation",
            "nested-failure",
            "nested-modules-after-retry",
            "modules-after-reopening",
        ],
        prefix: "module-analysis-recovery",
    },
    Subject {
        scenario: crate::scenarios::RUST_MACRO_EXPANSION,
        control: crate::scenarios::DROPPED_MACRO_EXPANSION,
        checkpoints: &[
            "expanded",
            "read-only",
            "file-finder",
            "stale",
            "no-macro",
            "policy-disabled",
            "shortcut",
        ],
        prefix: "rust-macro-expansion",
    },
    Subject {
        scenario: crate::scenarios::RUST_OUTLINE,
        control: crate::scenarios::DROPPED_OUTLINE_SHORTCUT,
        checkpoints: &[
            "outline-menu",
            "outline-after-edit",
            "outline-child-selected",
            "outline-follows-down",
            "outline-follows-up",
            "outline-follows-back",
            "outline-other-tab",
            "outline-unserved",
            "outline-hidden",
            "outline-shortcut",
        ],
        prefix: "rust-outline",
    },
    Subject {
        scenario: crate::scenarios::RUST_STATUS,
        control: crate::scenarios::DROPPED_STATUS_RETRY,
        checkpoints: &[
            "discovering",
            "unchecked",
            "indexing-and-building",
            "analyzer-stopped",
            "checking",
            "compiler-error-dock-closed",
            "compiler-error",
            "retained-compiler-error",
            "live-problems",
            "rechecked",
            "configuration-changed",
            "clean-build-output",
            "automatic-check-result",
            "unrelated-check-held",
            "completion-unsaved",
            "external-reload-stale",
            "final",
        ],
        prefix: "rust-status",
    },
    Subject {
        scenario: crate::scenarios::PROBLEM_DETAILS,
        control: crate::scenarios::DROPPED_PROBLEM_DETAILS,
        checkpoints: &[
            "errors-before-notes",
            "cargo-error-details",
            "note-opened",
            "cargo-help-details",
            "cargo-explanation",
            "language-server-details",
            "details-after-refresh",
        ],
        prefix: "problem-details",
    },
    Subject {
        scenario: crate::scenarios::TOOLBAR_TARGETS,
        control: crate::scenarios::MISAIMED_TOOLBAR_RUN,
        checkpoints: &[
            "editor-differs-from-run-target",
            "run-tooltip",
            "ran-run-target",
            "unavailable-target",
            "unavailable-in-menu",
            "text-only",
            "text-below-icons",
            "narrow-text-below-icons",
            "narrow-text-only",
            "narrow-icons",
        ],
        prefix: "toolbar",
    },
    Subject {
        scenario: crate::scenarios::EDITOR_GROUPS,
        control: crate::scenarios::DROPPED_GROUP_TAB,
        checkpoints: &[
            "split-right",
            "two-files",
            "problem-in-focused-group",
            "one-file-twice",
            "one-view-closed",
            "covered-tabs-keep-their-places",
            "groups-resized",
            "split-down",
            "one-group-again",
        ],
        prefix: "editor-groups",
    },
];

/// Selects evidence from one scenario after the gate verifies it in full.
pub struct Review<'a> {
    pub scenario: &'a str,
    /// Checkpoint names to export. An empty list exports the whole scenario.
    pub checkpoints: &'a [&'a str],
    /// Require system chooser screenshots and keep them with selected checkpoints.
    pub pickers: bool,
}

/// The scenarios of [`SUBJECTS`] whose evidence is exported for review.
///
/// Each change replaces this list with the scenarios it adds or alters, so the
/// export holds only what reviewers of that change inspect. Evidence of every
/// other subject is still required but stays in the end-to-end directory.
pub const UNDER_REVIEW: &[Review<'_>] = &[Review {
    scenario: crate::scenarios::EDITOR_GROUPS,
    checkpoints: &[],
    pickers: false,
}];

// The supervisor archives at most 256 files per check and 1 GiB per attempt,
// and an attempt can pass the gate several times. These limits keep each
// export well inside both.

/// The most files one export may hold.
pub const MAX_FILES: usize = 120;

/// The most bytes one export may hold.
pub const MAX_BYTES: u64 = 96 * MIB;

const MIB: u64 = 1024 * 1024;

/// The parts of a checkpoint, by the suffix after its name.
const PARTS: [&str; 3] = ["png", "snapshot.json", "trace.json"];

/// One file to export, and the name it gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Export {
    pub source: PathBuf,
    pub name: String,
}

/// Checks the end-to-end evidence in `e2e` and the coverage summary at
/// `coverage`, and returns the files to export: the report, the files of the
/// scenarios named in `under_review` and the summary. Returns every problem
/// found instead when evidence of any subject is missing or `under_review`
/// names a scenario that is not a subject.
pub fn collect(
    e2e: &Path,
    coverage: &Path,
    under_review: &[Review<'_>],
) -> Result<Vec<Export>, Vec<String>> {
    let mut problems = Vec::new();
    let mut files = Vec::new();
    let report_path = e2e.join("report.json");
    let report: Value = match fs::read(&report_path)
        .map_err(|error| error.to_string())
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|error| error.to_string()))
    {
        Ok(report) => report,
        Err(error) => return Err(vec![format!("{}: {error}", report_path.display())]),
    };
    files.push(Export {
        source: report_path,
        name: "e2e-report.json".into(),
    });

    for review in under_review {
        if !SUBJECTS
            .iter()
            .any(|subject| subject.scenario == review.scenario)
        {
            problems.push(format!(
                "{} is under review but is not a subject",
                review.scenario
            ));
        }
    }
    for subject in SUBJECTS {
        let mut subject_files = Vec::new();
        collect_subject(&report, e2e, subject, &mut subject_files, &mut problems);
        if let Some(review) = under_review
            .iter()
            .find(|review| review.scenario == subject.scenario)
        {
            let is_picker = |file: &Export| {
                file.name.contains("-system-picker-") && file.name.ends_with(".png")
            };
            if review.pickers && !subject_files.iter().any(is_picker) {
                problems.push(format!(
                    "{} has no system chooser screenshots",
                    subject.scenario
                ));
            }
            if !review.checkpoints.is_empty() {
                let prefixes: Vec<_> = review
                    .checkpoints
                    .iter()
                    .map(|name| format!("-{name}."))
                    .collect();
                for (name, prefix) in review.checkpoints.iter().zip(&prefixes) {
                    if !subject_files.iter().any(|file| file.name.contains(prefix)) {
                        problems.push(format!(
                            "{} has no review evidence for `{name}`",
                            subject.scenario
                        ));
                    }
                }
                subject_files.retain(|file| {
                    prefixes.iter().any(|prefix| file.name.contains(prefix))
                        || (review.pickers && is_picker(file))
                });
            }
            files.append(&mut subject_files);
        }
    }

    if coverage.is_file() {
        files.push(Export {
            source: coverage.to_path_buf(),
            name: "coverage-summary.txt".into(),
        });
    } else {
        problems.push(format!("missing {}", coverage.display()));
    }
    if problems.is_empty() {
        Ok(files)
    } else {
        Err(problems)
    }
}

/// Checks the required checkpoints and all controls in a focused run.
pub fn check_focused(e2e: &Path, report: &Value, name: &str) -> Result<(), String> {
    let mut problems = Vec::new();
    let mut files = Vec::new();
    let checkpoints = SUBJECTS
        .iter()
        .find(|subject| subject.scenario == name)
        .map_or(&[][..], |subject| subject.checkpoints);
    collect_scenario(
        report,
        e2e,
        name,
        checkpoints,
        name,
        &mut files,
        &mut problems,
    );
    for control in report["negative_controls"].as_array().into_iter().flatten() {
        if let Some(control_name) = control["name"].as_str() {
            collect_control(
                e2e,
                control_name,
                Some(control),
                name,
                &mut files,
                &mut problems,
            );
        } else {
            problems.push("the report contains a control without a name".to_owned());
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("\n"))
    }
}

const RESOURCE_CHECKPOINTS: &[&str] = &["resource-action-scrolled", "resource-operations", "final"];

/// Requires the evidence of `subject` and adds its files to `files`.
fn collect_subject(
    report: &Value,
    e2e: &Path,
    subject: &Subject,
    files: &mut Vec<Export>,
    problems: &mut Vec<String>,
) {
    collect_scenario(
        report,
        e2e,
        subject.scenario,
        subject.checkpoints,
        subject.prefix,
        files,
        problems,
    );
    collect_control(
        e2e,
        subject.control,
        named(&report["negative_controls"], subject.control),
        subject.prefix,
        files,
        problems,
    );
    if subject.scenario == crate::scenarios::EXTERNAL_TERMINAL {
        let control = crate::scenarios::DROPPED_TERMINAL_SHORTCUT;
        collect_control(
            e2e,
            control,
            named(&report["negative_controls"], control),
            "external-terminal-shortcut",
            files,
            problems,
        );
    }
    if subject.scenario == crate::scenarios::GIT_REVIEW {
        for (control, prefix) in [
            (crate::scenarios::DROPPED_GIT_CHANGES, "git-open-changes"),
            (crate::scenarios::DROPPED_GIT_COMMIT, "git-commit-button"),
        ] {
            collect_control(
                e2e,
                control,
                named(&report["negative_controls"], control),
                prefix,
                files,
                problems,
            );
        }
    }
    if subject.scenario == crate::scenarios::RUST_FORMATTING {
        let scenario = crate::scenarios::RUSTFMT_PROJECT_STYLE;
        collect_scenario(
            report,
            e2e,
            scenario,
            &[scenario],
            scenario,
            files,
            problems,
        );
    }
    if subject.scenario == crate::scenarios::LANGUAGE_EDIT_PREVIEW {
        let resource = crate::scenarios::LANGUAGE_RESOURCE_PREVIEW;
        collect_scenario(
            report,
            e2e,
            resource,
            RESOURCE_CHECKPOINTS,
            resource,
            files,
            problems,
        );
        let control = crate::scenarios::DROPPED_EDIT_DISCLOSURE;
        collect_control(
            e2e,
            control,
            named(&report["negative_controls"], control),
            "language-edit-disclosure",
            files,
            problems,
        );
    }
}

/// Requires the named checkpoints and checks every checkpoint the scenario recorded.
fn collect_scenario(
    report: &Value,
    e2e: &Path,
    name: &str,
    checkpoints: &[&str],
    prefix: &str,
    files: &mut Vec<Export>,
    problems: &mut Vec<String>,
) {
    let scenario = named(&report["scenarios"], name);
    if scenario.and_then(|entry| entry["status"].as_str()) != Some("passed") {
        problems.push(format!("the report does not show {name} passed"));
    }
    let evidence: Vec<&str> = (scenario.and_then(|entry| entry["evidence"].as_array()))
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let folder = e2e.join(name);
    if checkpoints.is_empty() && !evidence.iter().any(|file| checkpoint(file).is_some()) {
        problems.push(format!("the report names no checkpoints of {name}"));
    }
    for wanted in checkpoints {
        let listed = evidence
            .iter()
            .any(|name| checkpoint(name).is_some_and(|(_, checkpoint)| checkpoint == *wanted));
        if !listed {
            problems.push(format!(
                "the report names no `{wanted}` checkpoint of {name}"
            ));
        }
    }
    if name == crate::scenarios::EXTERNAL_TERMINAL {
        let screen = "terminal-screen.txt";
        let source = folder.join(screen);
        if evidence.contains(&screen)
            && source
                .metadata()
                .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
        {
            files.push(Export {
                source,
                name: format!("{prefix}-{screen}"),
            });
        } else {
            problems.push("the external terminal shell recording is missing".into());
        }
    }
    for file in &evidence {
        if let Some((stem, _)) = checkpoint(file) {
            require_parts(&folder, stem, &format!("{prefix}-"), files, problems);
        } else if (file.ends_with(".png")
            || file.ends_with(".json")
            || file.ends_with(".killed.txt"))
            && !is_checkpoint_part(file)
            && folder.join(file).is_file()
        {
            files.push(Export {
                source: folder.join(file),
                name: format!("{prefix}-{file}"),
            });
        }
    }
}

/// Requires a detected fault and the three files captured after it.
fn collect_control(
    e2e: &Path,
    control_name: &str,
    control: Option<&Value>,
    prefix: &str,
    files: &mut Vec<Export>,
    problems: &mut Vec<String>,
) {
    if control.and_then(|entry| entry["detected"].as_bool()) != Some(true) {
        problems.push(format!("the report does not show {control_name} detected"));
    }
    let control_folder = e2e.join("negative-controls").join(control_name);
    match after_checkpoint(&control_folder) {
        Some(stem) => require_parts(
            &control_folder,
            &stem,
            &format!("{prefix}-negative-control-"),
            files,
            problems,
        ),
        None => problems.push(format!("missing {}/NN-after.png", control_folder.display())),
    }
}

/// The stem, such as `02-after`, of the screenshot a negative control saved
/// after its scenario failed. A system chooser screenshot taken earlier
/// moves its number.
fn after_checkpoint(folder: &Path) -> Option<String> {
    (fs::read_dir(folder).ok()?.flatten())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| checkpoint(name).is_some_and(|(_, checkpoint)| checkpoint == "after"))
        .min()
        .map(|name| name.trim_end_matches(".png").to_owned())
}

/// The files an export copies, after duplicates were left out.
#[derive(Debug)]
pub struct Plan {
    /// Each file to copy, with its size in bytes.
    pub files: Vec<(Export, u64)>,
    /// Each file left out as `(name, kept)`: its bytes equal those of the
    /// copied file named `kept`.
    pub duplicates: Vec<(String, String)>,
}

impl Plan {
    /// The total size of the files to copy.
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|(_, size)| size).sum()
    }

    /// Why the plan, together with the `existing` files it leaves in the
    /// export directory, exceeds [`MAX_FILES`] or [`MAX_BYTES`], with the
    /// five largest of them, or `None` within both.
    fn over_budget(&self, existing: &[(String, u64)]) -> Option<String> {
        let planned = (self.files.iter()).map(|(file, size)| (file.name.as_str(), *size));
        let mut all: Vec<(&str, u64)> = planned
            .chain(existing.iter().map(|(name, size)| (name.as_str(), *size)))
            .collect();
        let (count, bytes) = (all.len(), all.iter().map(|(_, size)| size).sum::<u64>());
        if count <= MAX_FILES && bytes <= MAX_BYTES {
            return None;
        }
        all.sort_by_key(|(_, size)| std::cmp::Reverse(*size));
        let mut message = format!(
            "{count} files, {bytes} bytes ({}) to export; the limit is \
             {MAX_FILES} files and {MAX_BYTES} bytes ({}).\n",
            mebibytes(bytes),
            mebibytes(MAX_BYTES)
        );
        if !existing.is_empty() {
            let existing_bytes: u64 = existing.iter().map(|(_, size)| size).sum();
            message.push_str(&format!(
                "Already in the export directory: {} of them, {existing_bytes} bytes ({}).\n",
                existing.len(),
                mebibytes(existing_bytes)
            ));
        }
        message.push_str("Largest files:\n");
        for (name, size) in all.into_iter().take(5) {
            message.push_str(&format!("  {} {name}\n", mebibytes(size)));
        }
        message.push_str(
            "Shorten UNDER_REVIEW, the list of scenarios under review in \
             crates/testkit/src/evidence.rs, or reduce screenshot size.",
        );
        Some(message)
    }
}

/// Why an export did not happen.
#[derive(Debug)]
pub enum ExportError {
    /// The files exceed the budget; nothing was copied.
    OverBudget(String),
    /// The export directory holds an entry that is not a regular file;
    /// nothing was copied.
    Destination(String),
    /// A file could not be read or copied.
    Io(io::Error),
}

impl fmt::Display for ExportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OverBudget(message) | Self::Destination(message) => {
                write!(formatter, "refused: {message}")
            }
            Self::Io(error) => write!(formatter, "cannot export: {error}"),
        }
    }
}

impl From<io::Error> for ExportError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Leaves out files whose bytes equal an earlier one's, checks the rest
/// against the budget and, with `into`, copies them there as regular files
/// with their export names. A file already in `into` with an export name is
/// replaced by a new file, not written into. Other regular files already in
/// `into` count toward the budget and are left in place. When
/// `into` holds anything but regular files, or the export is over the budget,
/// nothing is copied.
pub fn export(files: Vec<Export>, into: Option<&Path>) -> Result<Plan, ExportError> {
    let plan = plan(files)?;
    let existing = match into {
        Some(folder) => left_in(folder, &plan)?,
        None => Vec::new(),
    };
    if let Some(message) = plan.over_budget(&existing) {
        return Err(ExportError::OverBudget(message));
    }
    if let Some(folder) = into {
        fs::create_dir_all(folder)?;
        for (file, _) in &plan.files {
            let target = folder.join(&file.name);
            // An existing file may be linked under another name, which must
            // keep its bytes and the size the budget counted.
            match fs::remove_file(&target) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
                _ => {}
            }
            fs::copy(&file.source, target)?;
        }
    }
    Ok(plan)
}

/// The names and sizes of the regular files in `folder` that `plan` does not
/// overwrite. A missing folder holds none. Refuses a folder holding any other
/// kind of entry, because a directory would hide files from the budget and a
/// symbolic link would redirect a copy outside the folder.
fn left_in(folder: &Path, plan: &Plan) -> Result<Vec<(String, u64)>, ExportError> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut existing = Vec::new();
    for entry in entries {
        let entry = entry?;
        // `file_type` does not follow symbolic links.
        let kind = entry.file_type()?;
        if !kind.is_file() {
            let what = if kind.is_dir() {
                "a directory"
            } else if kind.is_symlink() {
                "a symbolic link"
            } else {
                "not a regular file"
            };
            return Err(ExportError::Destination(format!(
                "{} is {what}; the export directory may hold only regular files",
                entry.path().display()
            )));
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !plan.files.iter().any(|(file, _)| file.name == name) {
            existing.push((name, entry.metadata()?.len()));
        }
    }
    Ok(existing)
}

/// `files` with their sizes, without the files whose bytes equal an earlier
/// one's. Only files of equal size are compared, through [`same_bytes`].
fn plan(files: Vec<Export>) -> io::Result<Plan> {
    let mut plan = Plan {
        files: Vec::new(),
        duplicates: Vec::new(),
    };
    'files: for file in files {
        let size = fs::metadata(&file.source)?.len();
        for (kept, kept_size) in &plan.files {
            if *kept_size == size && same_bytes(&kept.source, &file.source)? {
                plan.duplicates.push((file.name, kept.name.clone()));
                continue 'files;
            }
        }
        plan.files.push((file, size));
    }
    Ok(plan)
}

/// How many bytes [`same_bytes`] holds of each file at a time.
const CHUNK: usize = 64 * 1024;

/// Whether the files at `a` and `b` hold the same bytes. Reads both in
/// chunks of [`CHUNK`] bytes and stops at the first difference.
fn same_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    let mut a = BufReader::with_capacity(CHUNK, File::open(a)?);
    let mut b = BufReader::with_capacity(CHUNK, File::open(b)?);
    loop {
        let (left, right) = (a.fill_buf()?, b.fill_buf()?);
        let length = left.len().min(right.len());
        if length == 0 {
            return Ok(left.is_empty() && right.is_empty());
        }
        if left[..length] != right[..length] {
            return Ok(false);
        }
        a.consume(length);
        b.consume(length);
    }
}

/// `bytes` in mebibytes with one decimal, such as `1.5 MiB`.
pub fn mebibytes(bytes: u64) -> String {
    let tenths = bytes * 10 / MIB;
    format!("{}.{} MiB", tenths / 10, tenths % 10)
}

/// The entry of `entries` with `name`.
fn named<'a>(entries: &'a Value, name: &str) -> Option<&'a Value> {
    (entries.as_array()?.iter()).find(|entry| entry["name"].as_str() == Some(name))
}

/// For a checkpoint screenshot such as `07-references-listed.png`, or
/// `second-01-restored.png` from a named instance, its stem and its name
/// without the instance and the number. A system chooser capture is never one:
/// the number in its name follows the trace and can have two digits.
fn checkpoint(name: &str) -> Option<(&str, &str)> {
    let stem = name.strip_suffix(".png")?;
    if stem.contains("system-picker-") {
        return None;
    }
    let mut rest = stem;
    loop {
        let (segment, after) = rest.split_once('-')?;
        if segment.len() == 2 && segment.bytes().all(|byte| byte.is_ascii_digit()) {
            return (!after.is_empty()).then_some((stem, after));
        }
        rest = after;
    }
}

/// Whether `name` is the snapshot or trace of a checkpoint, which is
/// exported with its screenshot.
fn is_checkpoint_part(name: &str) -> bool {
    PARTS[1..].iter().any(|part| {
        (name.strip_suffix(part))
            .and_then(|stem| stem.strip_suffix('.'))
            .is_some_and(|stem| checkpoint(&format!("{stem}.png")).is_some())
    })
}

/// Requires the screenshot, snapshot and trace of checkpoint `stem` in
/// `folder`, to be exported with `prefix`.
fn require_parts(
    folder: &Path,
    stem: &str,
    prefix: &str,
    files: &mut Vec<Export>,
    problems: &mut Vec<String>,
) {
    for part in PARTS {
        let source = folder.join(format!("{stem}.{part}"));
        if source.is_file() {
            files.push(Export {
                name: format!("{prefix}{stem}.{part}"),
                source,
            });
        } else {
            problems.push(format!("missing {}", source.display()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenarios::LANGUAGE_EDIT_PREVIEW;

    const NAVIGATION: &str = "rust-analyzer-diagnostics-and-navigation";
    const ASSISTANCE: &str = "rust-analyzer-assistance";

    fn subject(scenario: &str) -> &'static Subject {
        SUBJECTS
            .iter()
            .find(|subject| subject.scenario == scenario)
            .expect("the fixture includes this scenario")
    }

    /// Writes a file whose bytes, its path, differ from every other file's.
    fn write(path: &Path) {
        fs::write(path, path.to_string_lossy().as_bytes()).unwrap();
    }

    fn write_checkpoint(folder: &Path, stem: &str) {
        fs::create_dir_all(folder).unwrap();
        for part in PARTS {
            write(&folder.join(format!("{stem}.{part}")));
        }
    }

    /// A complete bundle as a passing gate leaves it.
    fn bundle() -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        let e2e = directory.path().join("e2e");
        let (mut scenarios, mut controls) = (Vec::new(), Vec::new());
        for subject in SUBJECTS {
            let folder = e2e.join(subject.scenario);
            let control = e2e.join("negative-controls").join(subject.control);
            fs::create_dir_all(&folder).unwrap();
            let mut evidence = vec![
                "app.trace.json".to_owned(),
                "system-picker-20.png".to_owned(),
            ];
            for (index, checkpoint) in subject.checkpoints.iter().enumerate() {
                let stem = format!("{:02}-{checkpoint}", index + 2);
                write_checkpoint(&folder, &stem);
                evidence.push(format!("{stem}.png"));
            }
            write(&folder.join("system-picker-20.png"));
            if subject.scenario == crate::scenarios::EXTERNAL_TERMINAL {
                write(&folder.join("terminal-screen.txt"));
                evidence.push("terminal-screen.txt".into());
            }
            write_checkpoint(&control, "01-after");
            scenarios.push(serde_json::json!({
                "name": subject.scenario, "status": "passed", "evidence": evidence,
            }));
            controls.push(serde_json::json!({ "name": subject.control, "detected": true }));
        }
        for extra_control in [
            crate::scenarios::DROPPED_GIT_CHANGES,
            crate::scenarios::DROPPED_GIT_COMMIT,
            crate::scenarios::DROPPED_TERMINAL_SHORTCUT,
        ] {
            write_checkpoint(
                &e2e.join("negative-controls").join(extra_control),
                "01-after",
            );
            controls.push(serde_json::json!({ "name": extra_control, "detected": true }));
        }
        let style = crate::scenarios::RUSTFMT_PROJECT_STYLE;
        let checkpoint = format!("01-{style}");
        write_checkpoint(&e2e.join(style), &checkpoint);
        scenarios.push(serde_json::json!({
            "name": style, "status": "passed", "evidence": [format!("{checkpoint}.png")],
        }));
        let resource = crate::scenarios::LANGUAGE_RESOURCE_PREVIEW;
        let folder = e2e.join(resource);
        let evidence: Vec<_> = RESOURCE_CHECKPOINTS
            .iter()
            .enumerate()
            .map(|(index, checkpoint)| {
                let stem = format!("{:02}-{checkpoint}", index + 1);
                write_checkpoint(&folder, &stem);
                format!("{stem}.png")
            })
            .collect();
        scenarios.push(serde_json::json!({
            "name": resource, "status": "passed", "evidence": evidence,
        }));
        let disclosure = crate::scenarios::DROPPED_EDIT_DISCLOSURE;
        write_checkpoint(&e2e.join("negative-controls").join(disclosure), "01-after");
        controls.push(serde_json::json!({ "name": disclosure, "detected": true }));
        let report = serde_json::json!({
            "scenarios": scenarios,
            "negative_controls": controls,
        });
        fs::write(e2e.join("report.json"), report.to_string()).unwrap();
        fs::write(directory.path().join("summary.txt"), "TOTAL").unwrap();
        directory
    }

    fn navigation_evidence(report: &mut Value) -> &mut Vec<Value> {
        let scenario = report["scenarios"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry["name"] == NAVIGATION)
            .unwrap();
        scenario["evidence"].as_array_mut().unwrap()
    }

    /// Every subject's scenario, all under review.
    fn all() -> Vec<&'static str> {
        SUBJECTS.iter().map(|subject| subject.scenario).collect()
    }

    fn check_reviewing(
        directory: &tempfile::TempDir,
        under_review: &[&str],
    ) -> Result<Vec<Export>, Vec<String>> {
        collect(
            &directory.path().join("e2e"),
            &directory.path().join("summary.txt"),
            &under_review
                .iter()
                .map(|scenario| Review {
                    scenario,
                    checkpoints: &[],
                    pickers: false,
                })
                .collect::<Vec<_>>(),
        )
    }

    fn check(directory: &tempfile::TempDir) -> Result<Vec<Export>, Vec<String>> {
        check_reviewing(directory, &all())
    }

    #[test]
    fn focused_checks_require_each_session_faults_after_checkpoint() {
        let directory = bundle();
        let e2e = directory.path().join("e2e");
        let mut report: Value =
            serde_json::from_slice(&fs::read(e2e.join("report.json")).unwrap()).unwrap();
        let scenario = "session-restore-across-restart";
        let first = "dropped-pointer-reopening-a-recent-project";
        let second = "misaimed-pointer-reopening-a-recent-project";
        let positive = named(&report["scenarios"], scenario).unwrap().clone();
        report["scenarios"] = serde_json::json!([positive]);
        report["negative_controls"] = serde_json::json!([
            {"name": first, "detected": true},
            {"name": second, "detected": true},
        ]);
        let control = e2e.join("negative-controls").join(second);
        write_checkpoint(&control, "02-after");
        check_focused(&e2e, &report, scenario).unwrap();
        let trace = control.join("02-after.trace.json");
        fs::remove_file(&trace).unwrap();
        let error = check_focused(&e2e, &report, scenario).unwrap_err();
        assert!(error.contains(&trace.display().to_string()), "{error}");
        write(&trace);
        check_focused(&e2e, &report, scenario).unwrap();
    }

    #[test]
    fn focused_checks_require_checkpoints_for_unlisted_scenarios() {
        let directory = tempfile::tempdir().unwrap();
        let e2e = directory.path();
        let scenario = "native-plugin-view";
        let folder = e2e.join(scenario);
        write_checkpoint(&folder, "01-final");
        write_checkpoint(&e2e.join("negative-controls/stale-pixels"), "02-after");
        let mut report = serde_json::json!({
            "scenarios": [{"name": scenario, "status": "passed", "evidence": ["01-final.png"]}],
            "negative_controls": [{"name": "stale-pixels", "detected": true}],
        });
        check_focused(e2e, &report, scenario).unwrap();
        fs::remove_file(folder.join("01-final.png")).unwrap();
        let error = check_focused(e2e, &report, scenario).unwrap_err();
        assert!(error.contains("01-final.png"), "{error}");
        report["scenarios"][0]["evidence"] = serde_json::json!([]);
        let error = check_focused(e2e, &report, scenario).unwrap_err();
        assert!(error.contains("the report names no checkpoints"), "{error}");
    }

    #[test]
    fn focused_checks_require_positive_evidence_when_controls_are_skipped() {
        let directory = bundle();
        let e2e = directory.path().join("e2e");
        let subject = subject(NAVIGATION);
        let mut report: Value =
            serde_json::from_slice(&fs::read(e2e.join("report.json")).unwrap()).unwrap();
        report["negative_controls"] = serde_json::json!([]);
        check_focused(&e2e, &report, subject.scenario).unwrap();
        let snapshot = format!("02-{}.snapshot.json", subject.checkpoints[0]);
        fs::remove_file(e2e.join(subject.scenario).join(&snapshot)).unwrap();
        let error = check_focused(&e2e, &report, subject.scenario).unwrap_err();
        assert!(error.contains(&snapshot), "{error}");
    }

    /// The names of the regular files in `folder`, sorted.
    fn listed(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = (fs::read_dir(folder).unwrap())
            .map(|entry| {
                let entry = entry.unwrap();
                assert!(entry.file_type().unwrap().is_file());
                entry.file_name().to_string_lossy().into_owned()
            })
            .collect();
        names.sort();
        names
    }

    /// The files one subject exports, including ancillary controls and chooser evidence.
    fn exported_by(subject: &Subject) -> usize {
        let disclosure = usize::from(subject.scenario == LANGUAGE_EDIT_PREVIEW);
        let style = usize::from(subject.scenario == crate::scenarios::RUST_FORMATTING);
        let git_open = usize::from(subject.scenario == crate::scenarios::GIT_REVIEW);
        let terminal = usize::from(subject.scenario == crate::scenarios::EXTERNAL_TERMINAL);
        subject.checkpoints.len() * 3
            + 1
            + (1 + disclosure + git_open * 2 + terminal) * 3
            + disclosure * RESOURCE_CHECKPOINTS.len() * 3
            + style * 3
            + terminal
    }

    #[test]
    fn a_bundle_within_budget_is_exported_as_flat_uniquely_named_files() {
        let directory = bundle();
        for (reviewed, expected) in [
            (
                NAVIGATION,
                [
                    "rust-navigation-02-diagnostic-underlined.png",
                    "rust-navigation-07-references-listed.trace.json",
                    "rust-navigation-system-picker-20.png",
                    "rust-navigation-negative-control-01-after.snapshot.json",
                ],
            ),
            (
                ASSISTANCE,
                [
                    "rust-assistance-03-signature-shown.png",
                    "rust-assistance-06-code-actions-listed.trace.json",
                    "rust-assistance-07-unnamed-parameters-title.png",
                    "rust-assistance-negative-control-01-after.png",
                ],
            ),
        ] {
            let under_review = [reviewed, LANGUAGE_EDIT_PREVIEW];
            let files = check_reviewing(&directory, &under_review).unwrap();
            // The report, the reviewed subjects' files and the coverage summary.
            let subjects: usize = under_review.into_iter().map(subject).map(exported_by).sum();
            assert_eq!(files.len(), 1 + subjects + 1);
            let into = directory.path().join(format!("artifacts-{reviewed}"));
            let plan = export(files, Some(&into)).unwrap();
            assert!(plan.duplicates.is_empty(), "{:?}", plan.duplicates);
            let names = listed(&into);
            assert_eq!(names.len(), 1 + subjects + 1, "names are unique");
            let always = [
                "e2e-report.json",
                "coverage-summary.txt",
                "language-edit-preview-02-preview.png",
                "language-resource-preview-01-resource-action-scrolled.png",
                "language-resource-preview-02-resource-operations.png",
                "language-edit-preview-05-last-file.snapshot.json",
                "language-edit-disclosure-negative-control-01-after.trace.json",
                "language-edit-preview-negative-control-01-after.trace.json",
            ];
            for name in always.into_iter().chain(expected) {
                assert!(names.contains(&name.to_owned()), "{name} in {names:?}");
            }
        }
    }

    #[test]
    fn a_scenario_outside_the_review_list_is_checked_but_not_exported() {
        let reviewed = subject(NAVIGATION);
        let directory = bundle();
        let names: Vec<String> = check_reviewing(&directory, &[reviewed.scenario])
            .unwrap()
            .into_iter()
            .map(|file| file.name)
            .collect();
        assert_eq!(names.len(), 1 + exported_by(reviewed) + 1, "{names:?}");
        for subject in SUBJECTS
            .iter()
            .filter(|subject| subject.scenario != reviewed.scenario)
        {
            let prefix = format!("{}-", subject.prefix);
            assert!(
                !names.iter().any(|name| name.starts_with(&prefix)),
                "{prefix} in {names:?}"
            );
        }

        let folder = directory.path().join("e2e").join(ASSISTANCE);
        fs::remove_file(folder.join("10-completions-listed.snapshot.json")).unwrap();
        let problems = check_reviewing(&directory, &[reviewed.scenario]).unwrap_err();
        assert!(problems[0].ends_with("10-completions-listed.snapshot.json"));

        let problems = check_reviewing(&bundle(), &["no-such-scenario"]).unwrap_err();
        assert_eq!(
            problems,
            ["no-such-scenario is under review but is not a subject"]
        );
    }

    #[test]
    fn git_review_exports_the_dock_navigation_screenshot_state_and_trace() {
        let directory = bundle();
        let files = collect(
            &directory.path().join("e2e"),
            &directory.path().join("summary.txt"),
            &[Review {
                scenario: crate::scenarios::GIT_REVIEW,
                checkpoints: &["dock-tab-navigation"],
                pickers: false,
            }],
        )
        .unwrap();
        let mut git: Vec<_> = files
            .iter()
            .filter_map(|file| file.name.strip_prefix("git-review-"))
            .map(|name| &name[3..])
            .collect();
        git.sort_unstable();
        assert_eq!(
            git,
            [
                "dock-tab-navigation.png",
                "dock-tab-navigation.snapshot.json",
                "dock-tab-navigation.trace.json",
            ]
        );
        let all_git = check_reviewing(&directory, &[crate::scenarios::GIT_REVIEW]).unwrap();
        assert!(
            all_git
                .iter()
                .any(|file| file.name.ends_with("-staged-hunk.png"))
        );
        assert!(
            all_git
                .iter()
                .any(|file| file.name.ends_with("-commit-created.trace.json"))
        );
    }

    #[test]
    fn an_empty_review_list_exports_only_the_report_and_the_summary() {
        let directory = bundle();
        let files = check_reviewing(&directory, &[]).unwrap();
        let into = directory.path().join("artifacts");
        export(files, Some(&into)).unwrap();
        assert_eq!(listed(&into), ["coverage-summary.txt", "e2e-report.json"]);

        let folder = directory.path().join("e2e").join(ASSISTANCE);
        fs::remove_file(folder.join("10-completions-listed.snapshot.json")).unwrap();
        let problems = check_reviewing(&directory, &[]).unwrap_err();
        assert!(problems[0].ends_with("10-completions-listed.snapshot.json"));
    }

    /// `count` files of distinct bytes in a new `files` folder of `directory`.
    fn distinct_files(directory: &Path, count: usize) -> Vec<Export> {
        let folder = directory.join("files");
        fs::create_dir_all(&folder).unwrap();
        (0..count)
            .map(|index| {
                let source = folder.join(format!("{index:03}.png"));
                write(&source);
                Export {
                    source,
                    name: format!("export-{index:03}.png"),
                }
            })
            .collect()
    }

    #[test]
    fn an_export_of_one_file_over_the_count_limit_copies_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let into = directory.path().join("artifacts");
        let files = distinct_files(directory.path(), MAX_FILES + 1);
        let Err(ExportError::OverBudget(message)) = export(files.clone(), Some(&into)) else {
            panic!("{} files were accepted", MAX_FILES + 1);
        };
        assert!(!into.exists(), "nothing is copied");
        assert!(
            message.starts_with(&format!("{} files, ", MAX_FILES + 1)),
            "{message}"
        );
        assert!(message.contains("Shorten UNDER_REVIEW"), "{message}");
        assert_eq!(
            message.matches("\n  ").count(),
            5,
            "five largest: {message}"
        );

        let plan = export(files[..MAX_FILES].to_vec(), Some(&into)).unwrap();
        assert_eq!(plan.files.len(), MAX_FILES);
        assert_eq!(listed(&into).len(), MAX_FILES);
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_file_leaves_its_hard_links_unchanged() {
        let directory = tempfile::tempdir().unwrap();
        let into = directory.path().join("artifacts");
        fs::create_dir_all(&into).unwrap();
        let files = distinct_files(directory.path(), 2);
        fs::write(into.join("other.txt"), "earlier").unwrap();
        fs::hard_link(into.join("other.txt"), into.join(&files[0].name)).unwrap();
        export(files.clone(), Some(&into)).unwrap();
        assert_eq!(fs::read(into.join("other.txt")).unwrap(), b"earlier");
        assert_eq!(
            fs::read(into.join(&files[0].name)).unwrap(),
            fs::read(&files[0].source).unwrap()
        );
        assert_eq!(
            listed(&into),
            ["export-000.png", "export-001.png", "other.txt"]
        );
    }

    #[test]
    fn files_left_in_the_export_directory_count_toward_the_budget() {
        let directory = tempfile::tempdir().unwrap();
        let into = directory.path().join("artifacts");
        fs::create_dir_all(&into).unwrap();
        let earlier = into.join("earlier.png");
        fs::write(&earlier, "kept").unwrap();
        let files = distinct_files(directory.path(), MAX_FILES);
        let Err(ExportError::OverBudget(message)) = export(files.clone(), Some(&into)) else {
            panic!("{} files were accepted", MAX_FILES + 1);
        };
        assert!(
            message.starts_with(&format!("{} files, ", MAX_FILES + 1)),
            "{message}"
        );
        assert!(
            message.contains("\nAlready in the export directory: 1 of them, 4 bytes (0.0 MiB).\n"),
            "{message}"
        );
        assert_eq!(listed(&into), ["earlier.png"], "nothing new is copied");
        assert_eq!(
            fs::read(&earlier).unwrap(),
            b"kept",
            "old files are untouched"
        );

        // A rerun overwrites its own names, which do not count twice.
        fs::remove_file(&earlier).unwrap();
        export(files.clone(), Some(&into)).unwrap();
        export(files, Some(&into)).unwrap();
        assert_eq!(listed(&into).len(), MAX_FILES);
    }

    /// One small export file with the name `coverage-summary.txt`.
    fn summary_export(directory: &Path) -> Vec<Export> {
        let source = directory.join("summary.txt");
        fs::write(&source, "TOTAL").unwrap();
        vec![Export {
            source,
            name: "coverage-summary.txt".into(),
        }]
    }

    #[test]
    fn an_export_directory_holding_a_directory_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let into = directory.path().join("artifacts");
        let nested = into.join("previous");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("trace.json"), "earlier").unwrap();
        let Err(ExportError::Destination(message)) =
            export(summary_export(directory.path()), Some(&into))
        else {
            panic!("an export directory holding a directory was accepted");
        };
        assert!(
            message.ends_with(
                "previous is a directory; the export directory may hold only regular files"
            ),
            "{message}"
        );
        assert_eq!(fs::read(nested.join("trace.json")).unwrap(), b"earlier");
        let entries: Vec<_> = fs::read_dir(&into).unwrap().collect();
        assert_eq!(entries.len(), 1, "nothing is copied");
    }

    #[cfg(unix)]
    #[test]
    fn an_export_directory_holding_a_symbolic_link_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let outside = directory.path().join("outside.txt");
        fs::write(&outside, "original").unwrap();
        for link in ["coverage-summary.txt", "unplanned.txt"] {
            let into = directory.path().join(format!("artifacts-{link}"));
            fs::create_dir_all(&into).unwrap();
            std::os::unix::fs::symlink(&outside, into.join(link)).unwrap();
            let Err(ExportError::Destination(message)) =
                export(summary_export(directory.path()), Some(&into))
            else {
                panic!("an export directory holding the link {link} was accepted");
            };
            assert!(
                message.contains(&format!("{link} is a symbolic link")),
                "{message}"
            );
            assert_eq!(
                fs::read(&outside).unwrap(),
                b"original",
                "the link target is untouched"
            );
            let entries: Vec<_> = fs::read_dir(&into).unwrap().collect();
            assert_eq!(entries.len(), 1, "nothing is copied");
        }
    }

    #[test]
    fn an_export_of_one_byte_over_the_size_limit_copies_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let into = directory.path().join("artifacts");
        // A sparse file has the limit's size without using that much disk.
        let large = directory.path().join("large.png");
        fs::File::create(&large)
            .unwrap()
            .set_len(MAX_BYTES)
            .unwrap();
        let small = directory.path().join("small.txt");
        fs::write(&small, "x").unwrap();
        let files = vec![
            Export {
                source: large,
                name: "large.png".into(),
            },
            Export {
                source: small,
                name: "small.txt".into(),
            },
        ];
        let Err(ExportError::OverBudget(message)) = export(files.clone(), Some(&into)) else {
            panic!("{} bytes were accepted", MAX_BYTES + 1);
        };
        assert!(!into.exists(), "nothing is copied");
        assert!(
            message.starts_with(&format!("2 files, {} bytes (96.0 MiB)", MAX_BYTES + 1)),
            "{message}"
        );
        assert!(
            message.contains("\n  96.0 MiB large.png\n  0.0 MiB small.txt\n"),
            "{message}"
        );
        assert!(message.contains("reduce screenshot size"), "{message}");

        let plan = export(files[..1].to_vec(), None).unwrap();
        assert_eq!(plan.bytes(), MAX_BYTES, "the limit itself is accepted");
    }

    #[test]
    fn files_of_equal_bytes_are_exported_once() {
        let directory = tempfile::tempdir().unwrap();
        let into = directory.path().join("artifacts");
        let source = |name: &str, bytes: &str| {
            let path = directory.path().join(name);
            fs::write(&path, bytes).unwrap();
            Export {
                source: path,
                name: format!("export-{name}"),
            }
        };
        let files = vec![
            source("09-step.png", "same"),
            source("10-final.png", "same"),
            source("other.png", "else"),
            source("app.trace.json", "same"),
        ];
        let plan = export(files, Some(&into)).unwrap();
        assert_eq!(
            plan.duplicates,
            [
                (
                    "export-10-final.png".to_owned(),
                    "export-09-step.png".to_owned()
                ),
                (
                    "export-app.trace.json".to_owned(),
                    "export-09-step.png".to_owned()
                ),
            ]
        );
        assert_eq!(listed(&into), ["export-09-step.png", "export-other.png"]);
        assert_eq!(plan.bytes(), 8);
    }

    #[test]
    fn files_longer_than_one_chunk_are_compared_to_their_last_byte() {
        let directory = tempfile::tempdir().unwrap();
        let bytes = vec![7u8; 2 * CHUNK + 1];
        let mut last_differs = bytes.clone();
        *last_differs.last_mut().unwrap() = 8;
        let mut files = Vec::new();
        for (name, content) in [
            ("a.png", &bytes),
            ("b.png", &last_differs),
            ("c.png", &bytes),
        ] {
            let source = directory.path().join(name);
            fs::write(&source, content).unwrap();
            files.push(Export {
                source,
                name: name.into(),
            });
        }
        let plan = export(files, None).unwrap();
        let kept: Vec<&str> = (plan.files.iter())
            .map(|(file, _)| file.name.as_str())
            .collect();
        assert_eq!(kept, ["a.png", "b.png"]);
        assert_eq!(plan.duplicates, [("c.png".to_owned(), "a.png".to_owned())]);
    }

    #[test]
    fn sizes_are_shown_in_mebibytes_with_one_decimal() {
        assert_eq!(mebibytes(0), "0.0 MiB");
        assert_eq!(mebibytes(MIB * 3 / 2), "1.5 MiB");
        assert_eq!(mebibytes(MAX_BYTES), "96.0 MiB");
    }

    /// The session subject, whose checkpoints carry an instance name.
    fn session() -> &'static Subject {
        SUBJECTS
            .iter()
            .find(|subject| subject.scenario == "session-restore-across-restart")
            .unwrap()
    }

    /// Renames the session checkpoints as a restarting scenario names them,
    /// listing each part and the instances' state files, as its report does.
    fn tag_session_checkpoints(directory: &tempfile::TempDir) {
        let subject = session();
        let folder = directory.path().join("e2e").join(subject.scenario);
        let mut evidence = vec![
            "first.state.json".to_owned(),
            "second.exit-report.json".to_owned(),
        ];
        write(&folder.join("first.state.json"));
        write(&folder.join("second.exit-report.json"));
        for (index, checkpoint) in subject.checkpoints.iter().enumerate() {
            let stem = format!("{:02}-{checkpoint}", index + 2);
            let tagged = format!("second-{stem}");
            for part in PARTS {
                fs::rename(
                    folder.join(format!("{stem}.{part}")),
                    folder.join(format!("{tagged}.{part}")),
                )
                .unwrap();
                evidence.push(format!("{tagged}.{part}"));
            }
        }
        let path = directory.path().join("e2e/report.json");
        let mut report: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let entry = (report["scenarios"].as_array_mut().unwrap().iter_mut())
            .find(|entry| entry["name"] == subject.scenario)
            .unwrap();
        entry["evidence"] = serde_json::json!(evidence);
        fs::write(&path, report.to_string()).unwrap();
    }

    #[test]
    fn checkpoints_of_a_named_instance_are_exported_once_with_their_state_files() {
        let directory = bundle();
        tag_session_checkpoints(&directory);
        let files = check(&directory).unwrap();
        let names: Vec<&str> = files.iter().map(|file| file.name.as_str()).collect();
        let mut unique = names.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), names.len(), "names are unique: {names:?}");
        for name in [
            "session-restore-second-03-restored.png",
            "session-restore-second-03-restored.snapshot.json",
            "session-restore-second-06-recent-project-in-empty-start.trace.json",
            "session-restore-first.state.json",
            "session-restore-second.exit-report.json",
            "session-restore-negative-control-01-after.png",
        ] {
            assert!(names.contains(&name), "{name} in {names:?}");
        }
        let subject = session();
        let session_files = names
            .iter()
            .filter(|name| name.starts_with("session-restore-"))
            .count();
        assert_eq!(session_files, subject.checkpoints.len() * 3 + 2 + 3);

        for missing in [
            "second-02-before-exit.png",
            "second-04-recent-projects.snapshot.json",
            "second-05-empty-start.trace.json",
        ] {
            let directory = bundle();
            tag_session_checkpoints(&directory);
            let folder = directory.path().join("e2e").join(subject.scenario);
            fs::remove_file(folder.join(missing)).unwrap();
            let problems = check(&directory).unwrap_err();
            assert!(
                problems.iter().any(|problem| problem.ends_with(missing)),
                "{missing}: {problems:?}"
            );
        }
    }

    #[test]
    fn checkpoint_names_need_a_two_digit_number_and_a_name() {
        assert_eq!(
            checkpoint("07-references-listed.png"),
            Some(("07-references-listed", "references-listed"))
        );
        assert_eq!(
            checkpoint("redirect-edit-01-draft.png"),
            Some(("redirect-edit-01-draft", "draft"))
        );
        for name in [
            "system-picker-20.png",
            "first-system-picker-21.png",
            "system-picker-42-replace.png",
            "system-picker-42-entry-1.png",
            "01-.png",
            "07-final.trace.json",
        ] {
            assert_eq!(checkpoint(name), None, "{name}");
        }
        assert!(is_checkpoint_part("second-01-restored.snapshot.json"));
        assert!(!is_checkpoint_part("second.snapshot.json"));
        assert!(!is_checkpoint_part("first.state.json"));
    }

    #[test]
    fn a_control_screenshot_numbered_after_a_chooser_screenshot_is_found() {
        let directory = bundle();
        let control =
            (directory.path().join("e2e/negative-controls")).join(subject(NAVIGATION).control);
        write(&control.join("system-picker-21.png"));
        for part in PARTS {
            fs::rename(
                control.join(format!("01-after.{part}")),
                control.join(format!("02-after.{part}")),
            )
            .unwrap();
        }
        let names: Vec<String> = check(&directory)
            .unwrap()
            .into_iter()
            .map(|file| file.name)
            .collect();
        assert!(
            names.contains(&"rust-navigation-negative-control-02-after.trace.json".to_owned()),
            "{names:?}"
        );
    }

    #[test]
    fn a_capture_of_the_choosers_own_prompt_is_exported_without_a_snapshot_or_trace() {
        let directory = bundle();
        let e2e = directory.path().join("e2e");
        let capture = "system-picker-42-replace.png";
        write(&e2e.join(NAVIGATION).join(capture));
        let path = e2e.join("report.json");
        let mut report: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let evidence = navigation_evidence(&mut report);
        evidence.push(capture.into());
        fs::write(&path, report.to_string()).unwrap();
        let exported = format!("{}-{capture}", subject(NAVIGATION).prefix);
        let files = check(&directory).unwrap();
        assert!(files.iter().any(|file| file.name == exported), "{exported}");
        let selected = collect(
            &e2e,
            &directory.path().join("summary.txt"),
            &[Review {
                scenario: NAVIGATION,
                checkpoints: &["diagnostic-underlined"],
                pickers: true,
            }],
        )
        .unwrap();
        assert!(
            selected.iter().any(|file| file.name == exported),
            "{exported}"
        );
        assert_eq!(selected.len(), 7);
    }

    #[test]
    fn one_missing_checkpoint_file_fails_although_others_of_its_kind_remain() {
        for (scenario, missing) in [
            (NAVIGATION, "02-diagnostic-underlined.png"),
            (NAVIGATION, "05-definition-opened.snapshot.json"),
            (NAVIGATION, "12-final.trace.json"),
            (ASSISTANCE, "10-completions-listed.snapshot.json"),
            (LANGUAGE_EDIT_PREVIEW, "02-preview.trace.json"),
        ] {
            let directory = bundle();
            let file = directory.path().join("e2e").join(scenario).join(missing);
            fs::remove_file(&file).unwrap();
            let problems = check(&directory).unwrap_err();
            assert_eq!(problems.len(), 1, "{problems:?}");
            assert!(problems[0].ends_with(missing), "{problems:?}");
            write(&file);
            check(&directory).unwrap();
        }
        for name in SUBJECTS.iter().map(|subject| subject.control).chain([
            crate::scenarios::DROPPED_GIT_CHANGES,
            crate::scenarios::DROPPED_TERMINAL_SHORTCUT,
        ]) {
            let directory = bundle();
            let control = directory.path().join("e2e/negative-controls").join(name);
            fs::remove_file(control.join("01-after.trace.json")).unwrap();
            assert!(check(&directory).unwrap_err()[0].ends_with("01-after.trace.json"));
            fs::remove_file(control.join("01-after.png")).unwrap();
            assert!(check(&directory).unwrap_err()[0].ends_with("NN-after.png"));
        }
        // The chooser screenshot has no snapshot or trace and is optional.
        let directory = bundle();
        fs::remove_file(
            directory
                .path()
                .join("e2e")
                .join(NAVIGATION)
                .join("system-picker-20.png"),
        )
        .unwrap();
        let subjects: usize = SUBJECTS.iter().map(exported_by).sum();
        assert_eq!(check(&directory).unwrap().len(), 1 + subjects - 1 + 1);
    }

    #[test]
    fn the_report_must_name_every_inspected_checkpoint_and_both_outcomes() {
        let rewrite = |change: &dyn Fn(&mut Value)| {
            let directory = bundle();
            let path = directory.path().join("e2e/report.json");
            let mut report: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            change(&mut report);
            fs::write(&path, report.to_string()).unwrap();
            check(&directory).unwrap_err()
        };
        let problems = rewrite(&|report| {
            let evidence = navigation_evidence(report);
            evidence.retain(|name| name != "07-references-listed.png");
        });
        assert_eq!(
            problems,
            [format!(
                "the report names no `references-listed` checkpoint of {}",
                NAVIGATION
            )]
        );
        for (index, subject) in SUBJECTS.iter().enumerate() {
            let problems =
                rewrite(&|report| report["scenarios"][index]["status"] = "failed".into());
            assert_eq!(
                problems,
                [format!(
                    "the report does not show {} passed",
                    subject.scenario
                )]
            );
            let problems =
                rewrite(&|report| report["negative_controls"][index]["detected"] = false.into());
            assert_eq!(
                problems,
                [format!(
                    "the report does not show {} detected",
                    subject.control
                )]
            );
        }

        let directory = bundle();
        fs::remove_file(directory.path().join("e2e/report.json")).unwrap();
        assert!(check(&directory).unwrap_err()[0].contains("report.json"));
    }

    #[test]
    fn everyday_evidence_requires_the_cargo_retry_checkpoints() {
        let directory = tempfile::tempdir().unwrap();
        let name = crate::scenarios::EVERYDAY_RUST;
        let report = serde_json::json!({ "scenarios": [{ "name": name, "status": "passed" }] });
        let mut problems = Vec::new();
        collect_scenario(
            &report,
            directory.path(),
            name,
            &["cargo-retried", "diagnostic-dismissed"],
            "everyday-rust",
            &mut Vec::new(),
            &mut problems,
        );
        assert_eq!(
            problems,
            ["cargo-retried", "diagnostic-dismissed"]
                .map(|wanted| format!("the report names no `{wanted}` checkpoint of {name}"))
        );
    }

    #[test]
    fn the_wrong_test_control_requires_a_detection_and_checkpoint() {
        let directory = bundle();
        let e2e = directory.path().join("e2e");
        let path = e2e.join("report.json");
        let mut report: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let controls = report["negative_controls"].as_array_mut().unwrap();
        controls.retain(|entry| entry["name"] != crate::scenarios::WRONG_SOURCE_TEST);
        let control = e2e
            .join("negative-controls")
            .join(crate::scenarios::WRONG_SOURCE_TEST);
        fs::remove_dir_all(&control).unwrap();
        fs::write(path, report.to_string()).unwrap();
        assert_eq!(
            check(&directory).unwrap_err(),
            [
                format!(
                    "the report does not show {} detected",
                    crate::scenarios::WRONG_SOURCE_TEST
                ),
                format!("missing {}/NN-after.png", control.display()),
            ]
        );
    }
}
