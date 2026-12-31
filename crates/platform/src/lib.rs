//! RetroWork platform kernel.
//!
//! This crate has no UI toolkit dependency. It defines:
//!
//! - **Identity**: validated ids for modules, commands, views, menus and
//!   document kinds ([`id`]).
//! - **Modules**: manifests, dependency validation and transactional
//!   activation ([`module`], [`resolve`], [`activation`]).
//! - **Contributions**: commands, menus, context menus, toolbar items, key
//!   bindings, docked views, document factories and extension points
//!   ([`contribution`]).
//! - **View models**: tree, table, text and property content with user events
//!   ([`model`]), and reviews of changed files ([`review`], [`changes`]).
//! - **Shell state**: open documents, active views, status, output, event
//!   trace ([`shell`]), and the editor groups that show the documents
//!   ([`groups`]).
//! - **Persistence**: crash-safe state storage ([`state`]) and recovery of
//!   unsaved document text after an interrupted session ([`recovery`]).
//! - **Settings**: typed settings with defaults, read from a user and a
//!   project TOML file and applied when the files change ([`settings`]).
//! - **Packages**: declarative and process packages loaded from disk
//!   ([`package`], [`external`]).
//!
//! # Extension points for module authors
//!
//! | To add | Use |
//! |---|---|
//! | An action | [`ActivationContext::command`] |
//! | A menu, menu item, toolbar button, shortcut | [`ActivationContext::menu`], [`ActivationContext::menu_item`], [`ActivationContext::toolbar_item`], [`ActivationContext::key_binding`] |
//! | An item in the context menu of the editor, a document tab, a tree node or a list row | [`ActivationContext::context_menu_item`] with a [`MenuContext`] |
//! | A docked panel | [`ActivationContext::view`] with a [`ViewProvider`] |
//! | An arrangement of panels and buttons for one kind of work | [`ActivationContext::profile`] with a [`ProfileSpec`] |
//! | A document type for the centre area | [`ActivationContext::document_factory`] |
//! | Following open documents as they change | [`ActivationContext::observe_documents`] |
//! | Source editor gutter clicks | [`ActivationContext::on_gutter_click`] |
//! | An API for other modules | [`ActivationContext::provide`] / [`ActivationContext::require_service`] |
//! | A data hook other modules and packages can fill | [`ActivationContext::extension_point`] |
//! | A setting people can change in a settings file | [`ActivationContext::setting`] |
//! | Files of the project and its programs | [`Module::works`] and [`ServiceAccess::host`] |
//! | Other background work | [`Inbox::post_blocking`] from the worker thread |
//!
//! A front end drives the platform through [`Platform::execute`],
//! [`Platform::view_event`] and [`Platform::pump`], and draws what
//! [`Platform::contributions`] and [`Platform::shell`] describe.
//!
//! All of this needs the feature `window`, which is on by default. Without it, there is
//! only what works need beside the files.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

pub mod changes;
mod computer;
pub mod config_files;
pub mod dap;
pub mod document_file;
mod editor_text;
pub mod external;
pub mod framing;
pub mod id;
mod line_breaks;
mod list_folder;
mod neighbor;
pub mod own_log;
pub mod places;
pub mod recovery;
mod rest;
pub mod review;
pub mod state;
#[cfg(all(unix, feature = "test-support"))]
pub mod test_support;
mod text;
mod text_log;
pub mod text_search;
pub mod trial;
pub mod unsaved;
pub mod watch;
mod words;
pub mod workspace_edit;

// Only a window needs these.
#[cfg(feature = "window")]
pub mod activation;
#[cfg(feature = "window")]
mod alarm;
#[cfg(feature = "window")]
pub mod brackets;
#[cfg(feature = "window")]
pub mod buttons;
#[cfg(feature = "window")]
pub mod command;
#[cfg(feature = "window")]
pub mod contribution;
#[cfg(feature = "window")]
pub mod core;
#[cfg(feature = "window")]
mod diagnostics;
#[cfg(feature = "window")]
pub mod document_session;
#[cfg(feature = "window")]
mod form;
#[cfg(feature = "window")]
pub mod groups;
#[cfg(feature = "window")]
mod guard;
#[cfg(feature = "window")]
mod gutter;
#[cfg(feature = "window")]
pub mod host;
#[cfg(feature = "window")]
pub mod layout;
#[cfg(feature = "window")]
pub mod line_edit;
#[cfg(feature = "window")]
mod markdown;
#[cfg(feature = "window")]
pub mod model;
#[cfg(feature = "window")]
pub mod module;
#[cfg(feature = "window")]
mod named_folders;
#[cfg(feature = "window")]
mod native;
#[cfg(feature = "window")]
pub mod package;
#[cfg(feature = "window")]
mod palette;
#[cfg(feature = "window")]
mod path_list;
#[cfg(feature = "window")]
mod persistence;
#[cfg(feature = "window")]
mod platform;
#[cfg(feature = "window")]
pub mod profiles;
#[cfg(feature = "window")]
mod program_questions;
#[cfg(feature = "window")]
mod registry;
#[cfg(feature = "window")]
pub mod resolve;
#[cfg(feature = "window")]
pub mod services;
#[cfg(feature = "window")]
pub mod settings;
#[cfg(feature = "window")]
pub mod shell;
#[cfg(feature = "window")]
mod source_language;
#[cfg(feature = "window")]
pub mod steps;
#[cfg(feature = "window")]
pub mod tabs;

pub use computer::{Computer, TRASH_TOOL};
pub use editor_text::EditorText;
pub use id::{CommandId, DocumentId, DocumentKind, IdError, MenuId, ModuleId, ViewId};
pub use line_breaks::{LineBreak, MENU_LINE_BREAKS};
pub use neighbor::neighbor;
pub use state::{LoadOutcome, StateStore};
pub use text::{
    CodeMark, DiagnosticDetails, Fix, FixPart, Indentation, IndentationOrigin, MAX_GUTTER_MARKS,
    MAX_GUTTER_SNAPSHOT_MARKS, RelatedInformation, Severity, TextPoint, Tone,
};
pub use text_log::{TextLine, TextLog};
pub use words::{ago, counted, size};
#[cfg(feature = "window")]
pub use {
    activation::{ActivationContext, ContributedExtension, ExtensionCommit},
    alarm::Alarm,
    command::{
        AddressCommand, Choice, CommandContext, CommandDefinition, CommandError, CommandSpec,
        SourceDefinition,
    },
    contribution::{
        ContextMenuItem, Contributions, DocumentFactory, DocumentObserver, KeyBinding, KeyChord,
        MenuContext, MenuItem, MenuPlace, MenuSpec, OpenRequest, OpenedDocument, SessionState,
        StatusAction, StatusLabel, StatusPart, StatusProgress, ToolbarGroup, ToolbarItem,
        ViewAction, ViewLocation, ViewSpec,
    },
    form::{BarModel, FieldInput, FieldValue, FormField, FormModel, FormSection},
    groups::{EditorGroup, EditorGroups, GroupId, SplitAxis},
    guard::{Caller, Contributed, ModuleFailure, ModuleGuard},
    gutter::{GutterClick, GutterMark, GutterShape, PlacedGutterMark},
    layout::{DockLayout, DockState},
    line_edit::{
        FoldCommand, LineCommand, LineEdit, NewCaret, TextChange, next_comment_line, places_like,
        word_at,
    },
    markdown::markdown_text,
    model::{
        ChooserCommand, ChooserModel, ChooserRow, CloseError, CodeLine, FileCount, FilterModel,
        Followed, InputAction, InputModel, MarkdownModel, NameKind, PropertyModel, QuestionModel,
        Reveal, RowAction, RowKind, RowMark, RunState, SourceChoice, SourceChoiceEvent,
        SourceChoices, SourceModel, SourceStyle, TableColumn, TableModel, TableRow, TextModel,
        TreeModel, TreeNode, Typed, UnseenLine, ViewContent, ViewEvent, ViewProvider, nodes_to,
        typed_letters,
    },
    module::{
        ActivationError, Dependency, Extension, Module, ModuleDirectory, ModuleKind,
        ModuleManifest, ModuleReport, ModuleState, PLATFORM_API_VERSION, RejectReason,
    },
    named_folders::{NamedFolder, NamedFolders},
    native::{NativeModel, NativeProvider, NativeValue},
    package::{Package, PackageError, load_packages},
    palette::{PaletteCommand, PaletteMatch, matching_commands, matching_names},
    persistence::{Persistence, Shutdown, ShutdownWorker},
    platform::{Platform, PlatformBuilder, RecoveryOffer, RefusedDraft, ViewTarget},
    profiles::ProfileSpec,
    registry::Registry,
    services::{
        Completion, INBOX_CAPACITY, Inbox, ModuleResource, PostError, RejectedCompletion,
        ServiceAccess, Services,
    },
    settings::{Setting, SettingDefinition, SettingEntry, SettingProblem, SettingSource, Settings},
    shell::{
        Answer, Confirmation, DesktopRequest, Document, FocusTarget, FolderRequest, NamePart,
        NameRequest, NewPathRequest, OutputLog, PathRequest, Question, ResourceChange,
        SavePathRequest, Shell, Trace, TraceEvent,
    },
    source_language::{
        BlockComment, ClosingPair, LineComment, Quoted, SourceLanguage, SourceLanguages,
    },
    state::{PersistedState, SavedTabs, WindowSize},
};

use retrowork_host::{place::Place, work::Works};

/// Adds the works of the platform itself.
pub fn works(works: &mut Works) {
    works
        .add::<rest::Rest>()
        .add::<external::PluginProcess>()
        .add::<dap::RunAdapter>()
        .add::<places::FindNamedFiles>()
        .add::<watch::WatchFiles>()
        .add::<document_file::FindNewPath>()
        .add::<document_file::CreateFile>()
        .add::<document_file::EnsureFile>()
        .add::<computer::DescribeComputer>()
        .add::<config_files::KeepTexts>()
        .add::<list_folder::ListFolder>()
        .add::<places::FindNamed>()
        .add::<workspace_edit::CaptureFiles>()
        .add::<workspace_edit::EditFiles>()
        .add::<workspace_edit::RecoveredEdits>()
        .add::<workspace_edit::ForgetEdit>()
        .add::<recovery::AdoptDrafts>()
        .before_all(workspace_edit::recover);
}

/// The files and programs of this computer, for tests and for what runs before there is a
/// window.
#[expect(
    clippy::disallowed_methods,
    reason = "what runs before there is a window needs a place too"
)]
pub fn here() -> Place {
    Place::this_computer(Works::default())
}
