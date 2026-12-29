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

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

pub mod activation;
mod alarm;
pub use alarm::Alarm;
pub mod brackets;
pub mod buttons;
pub mod changes;
pub mod command;
mod computer;
pub use computer::{Computer, TRASH_TOOL};
pub mod config_files;
pub mod contribution;
pub mod core;
pub mod dap;
mod diagnostics;
pub mod document_file;
pub mod document_session;
mod editor_text;
pub use editor_text::EditorText;
pub mod external;
mod form;
pub mod framing;
pub mod groups;
mod gutter;
pub mod host;
pub mod id;
pub mod layout;
mod line_breaks;
pub mod line_edit;
mod markdown;
pub use markdown::markdown_text;
pub mod model;
pub mod module;
mod named_folders;
mod native;
pub mod own_log;
pub mod package;
mod palette;
mod persistence;
pub mod recovery;
pub use named_folders::{NamedFolder, NamedFolders};
pub use native::{NativeModel, NativeProvider, NativeValue};
mod path_list;
pub mod places;
mod platform;
pub mod profiles;
mod program_questions;
mod registry;
pub mod resolve;
pub use registry::Registry;
pub mod review;
pub mod services;
pub mod settings;
pub mod shell;
mod source_language;
pub use source_language::{ClosingPair, SourceLanguage, SourceLanguages};
pub mod state;
pub mod steps;
#[cfg(all(unix, feature = "test-support"))]
pub mod test_support;
mod text_log;
pub mod text_search;
pub mod trial;
pub mod unsaved;
pub mod watch;
mod words;
pub use words::{ago, counted, size};
pub mod workspace_edit;

pub use activation::{ActivationContext, ContributedExtension, ExtensionCommit};
pub use command::{
    AddressCommand, Choice, CommandContext, CommandDefinition, CommandError, CommandSpec,
    SourceDefinition,
};
pub use contribution::{
    ContextMenuItem, Contributions, DocumentFactory, DocumentObserver, KeyBinding, KeyChord,
    MenuContext, MenuItem, MenuPlace, MenuSpec, OpenRequest, OpenedDocument, SessionState,
    StatusAction, StatusLabel, StatusPart, StatusProgress, ToolbarGroup, ToolbarItem, ViewAction,
    ViewLocation, ViewSpec,
};
pub use form::{BarModel, FieldInput, FieldValue, FormField, FormModel, FormSection};
pub use groups::{EditorGroup, EditorGroups, GroupId, SplitAxis};
pub use gutter::{
    GutterClick, GutterMark, GutterShape, MAX_GUTTER_MARKS, MAX_GUTTER_SNAPSHOT_MARKS,
    PlacedGutterMark,
};
pub use id::{CommandId, DocumentKind, IdError, MenuId, ModuleId, ViewId};
pub use layout::{DockLayout, DockState};
pub use line_breaks::{LineBreak, MENU_LINE_BREAKS};
pub use line_edit::{
    FoldCommand, LineCommand, LineEdit, NewCaret, TextChange, next_comment_line, places_like,
    word_at,
};
pub use model::{
    ChooserCommand, ChooserModel, ChooserRow, CloseError, CodeLine, CodeMark, FileCount,
    FilterModel, Followed, Indentation, IndentationOrigin, InputAction, InputModel, MarkdownModel,
    NameKind, PropertyModel, Reveal, RowAction, RowKind, RowMark, RunState, Severity, SourceChoice,
    SourceChoiceEvent, SourceChoices, SourceModel, SourceStyle, TableColumn, TableModel, TableRow,
    TextModel, TextPoint, Tone, TreeModel, TreeNode, Typed, ViewContent, ViewEvent, ViewProvider,
    nodes_to, typed_letters,
};
pub use module::{
    ActivationError, Dependency, Extension, Module, ModuleDirectory, ModuleKind, ModuleManifest,
    ModuleReport, ModuleState, PLATFORM_API_VERSION, RejectReason,
};
pub use package::{Package, PackageError, load_packages};
pub use palette::{PaletteCommand, PaletteMatch, matching_commands, matching_names};
pub use platform::{Platform, PlatformBuilder, RecoveryOffer, RefusedDraft, ViewTarget};
pub use profiles::ProfileSpec;
pub use services::{
    Completion, INBOX_CAPACITY, Inbox, ModuleResource, PostError, RejectedCompletion,
    ServiceAccess, Services,
};
pub use settings::{
    Setting, SettingDefinition, SettingEntry, SettingProblem, SettingSource, Settings,
};
pub use shell::{
    Answer, Confirmation, DesktopRequest, Document, DocumentId, FocusTarget, FolderRequest,
    NamePart, NameRequest, NewPathRequest, OutputLog, PathRequest, Question, ResourceChange,
    SavePathRequest, Shell, Trace, TraceEvent,
};
pub use state::{LoadOutcome, PersistedState, StateStore, WindowSize};
pub mod tabs;
pub use text_log::{TextLine, TextLog};

pub use persistence::{Persistence, Shutdown, ShutdownWorker};

use retrowork_host::{place::Place, work::Works};

/// Adds the works of the platform itself.
pub fn works(works: &mut Works) {
    works
        .add::<host::Rest>()
        .add::<external::PluginProcess>()
        .add::<dap::RunAdapter>()
        .add::<places::FindNamedFiles>()
        .add::<watch::WatchFiles>()
        .add::<document_file::FindNewPath>()
        .add::<document_file::CreateFile>()
        .add::<document_file::EnsureFile>()
        .add::<computer::DescribeComputer>()
        .add::<config_files::KeepTexts>()
        .add::<path_list::ListFolder>()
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
