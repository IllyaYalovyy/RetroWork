//! Language servers: a bundled module that runs language servers for open
//! source files and keeps them in sync with the text being edited.
//!
//! The module is independent of any language. An adapter module depends on
//! [`MODULE_ID`] and registers a [`ServerSpec`] with the [`LanguageServers`]
//! service; the spec says which files the server handles, how to start it,
//! which folder it analyses and what it is configured with.
//!
//! For each root folder one server process runs. It is started when the first
//! document it handles is open, receives the full text of each open document
//! with a growing version after every change, and is told when documents
//! close. Its messages travel through bounded queues on background threads,
//! so a slow or stuck server never blocks the user interface. A server that
//! crashes or fails to initialize stays stopped until the user restarts it.
//! An interactive timeout cancels the request and reports the reason. The
//! user can retry on the same connection or use **Tools > Restart Language
//! Servers**. The **Language Servers** view lists
//! every server with its folder, state and number of documents; **Restart
//! Language Server** in the context menu of a row restarts only that server.
//!
//! Diagnostics that a server publishes for an open document are put on the
//! document's editing session, where the editor underlines them and the
//! Problems view lists them. Diagnostics older than the ones shown, of a
//! stopped process, or for a document that moved or closed are dropped.
//!
//! The Editor module's **Go** menu asks about the cursor's definition,
//! declaration, type, implementations, calls and references, and lists the
//! document's symbols in **Navigation**. **Go to Symbol** (Ctrl+T) opens a list
//! that finds the items of the workspace while a name is typed. Results open
//! through the Editor module. The server advertises which commands are
//! available.
//!
//! **Documentation**, a pane on the right, explains the code at the caret: what
//! it is, what its documentation says and which parameter a call expects next.
//! It opens on request, follows the caret, and can be pinned. **Types**, a pane
//! beside it, lists the lines of the function at the caret with the types and
//! lifetimes that its code leaves out.
//!
//! The editor's context menu offers Definition, References, Document Symbols
//! and the Code commands after clipboard commands. Right-clicking moves the
//! cursor to the clicked place first.
//!
//! Other modules send requests with [`LanguageServers::request`] and withdraw
//! them with [`LanguageServers::cancel`]. Answers that arrive for withdrawn
//! requests, for an earlier process of a restarted server, or after the
//! document changed are never applied to the current text.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

mod answers;
mod assist;
mod baseline;
mod connection;
mod deep_symbols;
mod documentation;
mod edits;
mod formatting;
mod navigation;
mod occurrences;
mod outline;
mod places;
mod progress;
mod roots;
mod semantic;
mod servers;
mod snippet;
mod source;
mod symbols;
mod text;
mod types;
mod uses;

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use assist::{Action, AssistView};
use navigation::{LocationsView, Query};
use retrowork_editor::found::FoundLists;
use retrowork_host::{task::ProcessSpec, work::Works};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    Dependency, MenuContext, MenuId, Module, ModuleManifest, Shell, SourceDefinition, StatusAction,
    TableColumn, TableModel, TableRow, Tone, ViewContent, ViewEvent, ViewId, ViewLocation,
    ViewProvider, core::MENU_TOOLS, counted,
};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use assist::Assist;
pub use edits::text_edits;
pub use formatting::{COMMAND_FORMAT_DOCUMENT, COMMAND_FORMAT_SELECTION};
pub use navigation::{MAX_RESULTS, Navigation};
pub use roots::{ServerRoots, WorkspaceRoot, share_roots};
pub use servers::WorkspaceAnalysis;
pub use servers::{
    LanguageServers, MAX_DIAGNOSTICS, MAX_PENDING_REQUESTS, REQUEST_TIMEOUT, RequestError,
    RequestHandle, ServerState, ServerStatus, WorkspaceFailure,
};
pub use servers::{file_uri, path_of};
pub use text::Encoding;
pub use uses::COMMAND_REVIEW_USES;

/// Module id that adapter modules depend on.
pub const MODULE_ID: &str = "retrowork.language-server";

/// Restarts every language server (Tools > Restart Language Servers).
pub const COMMAND_RESTART: &str = "language-server.restart";

/// Restarts only the server selected in the Language Servers view (Restart
/// Language Server in the context menu of its row).
pub const COMMAND_RESTART_SERVER: &str = "language-server.restart-server";

/// Opens the active project's server log.
pub const COMMAND_SHOW_LOG: &str = "language-server.show-log";

/// Id of the Language Server Log view.
pub const VIEW_LOG: &str = "language-server.log";

/// Id of the Language Servers view in the bottom dock.
pub const VIEW_SERVERS: &str = "language-server.servers";

/// Id of the References view in the bottom dock, which lists what a search for
/// references, definitions or calls found.
pub const VIEW_LOCATIONS: &str = "language-server.locations";
/// View id of the list that finds a symbol by its name.
pub const VIEW_SYMBOLS: &str = "language-server.symbols";

pub use retrowork_editor::MENU_GO;

/// Opens the definition of the symbol at the cursor (Go > Go to Definition).
pub const COMMAND_DEFINITION: &str = "language-server.definition";

/// Opens the declaration of the symbol at the cursor.
pub const COMMAND_DECLARATION: &str = "language-server.declaration";

/// Opens the type definition of the symbol at the cursor.
pub const COMMAND_TYPE_DEFINITION: &str = "language-server.type-definition";

/// Finds implementations of the symbol at the cursor.
pub const COMMAND_IMPLEMENTATIONS: &str = "language-server.implementations";

/// Lists callers and callees of the callable at the cursor.
pub const COMMAND_CALL_HIERARCHY: &str = "language-server.call-hierarchy";

/// Opens the list that finds a symbol of the workspace by its name.
pub const COMMAND_WORKSPACE_SYMBOLS: &str = "language-server.workspace-symbols";

/// Lists the references to the symbol at the cursor (Go > Find References).
pub const COMMAND_REFERENCES: &str = "language-server.references";

/// Lists the symbols of the active document (Go > Document Symbols).
pub const COMMAND_SYMBOLS: &str = "language-server.symbols";

/// Bottom dock view that asks for the name of a rename and previews language edits.
pub const VIEW_ASSIST: &str = "language-server.assist";

/// Pane in the right dock that explains the code at the caret.
pub const VIEW_DOCUMENTATION: &str = "language-server.documentation";

/// Pane in the right dock with the types that the function at the caret leaves out.
pub const VIEW_TYPES: &str = "language-server.types";

/// Id of the Code menu.
pub const MENU_CODE: &str = "code";

/// Lists completions at the cursor; picking one inserts it (Code > Complete).
pub const COMMAND_COMPLETE: &str = "language-server.complete";

/// Shows the signature of the call at the cursor in the Documentation pane
/// (Code > Signature Help).
pub const COMMAND_SIGNATURE: &str = "language-server.signature";

/// Shows the documentation of the symbol at the cursor in the Documentation
/// pane (Code > Show Documentation).
pub const COMMAND_DOCUMENTATION: &str = "language-server.documentation";

/// Shows the types that the function at the caret leaves out, in a pane of their
/// own (Code > Show Types).
pub const COMMAND_TYPES: &str = "language-server.show-types";

/// Keeps what the Documentation pane shows while the caret moves on.
pub const COMMAND_PIN_DOCUMENTATION: &str = "language-server.pin-documentation";

/// Asks for a new name, then renames the symbol at the cursor everywhere
/// (Code > Rename Symbol).
pub const COMMAND_RENAME: &str = "language-server.rename";

/// Asks for a rule, then replaces all code of one form with another
/// (Code > Replace Structurally…). The argument `rule` is what the user starts
/// with: `{"rule": "open($path, true) ==>> open_new($path)"}`.
pub const COMMAND_REPLACE: &str = "language-server.replace";

/// Lists code actions at the caret for the current selection or position.
/// Picking one opens the edit preview.
pub const COMMAND_CODE_ACTIONS: &str = "language-server.code-actions";

/// Runs an organize-imports action advertised by the active language server.
pub const COMMAND_ORGANIZE_IMPORTS: &str = "language-server.organize-imports";

/// Takes back the last edit that a language server made, in every document
/// it changed (Code > Undo Language Edit).
pub const COMMAND_UNDO_EDIT: &str = "language-server.undo-edit";

/// The folder that a language server owns, and how to start it there.
#[derive(Debug, Serialize, Deserialize)]
pub struct ResolvedWorkspace {
    /// Canonical workspace folder.
    pub root: PathBuf,
    /// A launch for standalone use, or a selection error to show on the server.
    pub process: Option<Result<ProcessSpec, String>>,
}

impl From<PathBuf> for ResolvedWorkspace {
    fn from(root: PathBuf) -> Self {
        Self {
            root,
            process: None,
        }
    }
}

/// Constructs a launch from open project state on the UI thread, when available.
pub type ServerProcess = Rc<dyn Fn(&Path) -> Option<Result<ProcessSpec, String>>>;

/// Configures a server from its workspace and the resolved launch, if available.
pub type ServerOptions = Rc<dyn Fn(&Path, Option<&ProcessSpec>) -> Value>;

/// How to run and configure a language server, registered by an adapter.
pub struct ServerSpec {
    /// Shown to the user and unique among registered servers, such as
    /// `rust-analyzer`.
    pub name: String,
    /// The protocol's language id of the documents, such as `rust`.
    pub language_id: String,
    /// File extensions the server handles, without the dot.
    pub extensions: Vec<String>,
    /// The program to run; found on `PATH` unless it is a path.
    pub program: String,
    /// Command-line arguments passed to `program`.
    pub args: Vec<String>,
    /// Overrides the launch of the [`ResolvedWorkspace`] when the project is open.
    pub process: Option<ServerProcess>,
    /// The initialization options sent with `initialize` to the server of
    /// a root folder. Called on the UI thread when the server starts and by
    /// [`LanguageServers::reconfigure`], so it must be cheap.
    pub initialization_options: ServerOptions,
    /// How to find the folder that the server for a file is started for. The adapter also
    /// [shares](share_roots) it with the works, which do this.
    pub roots: ServerRoots,
    /// Selects the command that locates a workspace from a known open project.
    pub workspace_command: Option<ServerProcess>,
    /// The request that makes a running server read its workspace again. A
    /// server without one is replaced instead.
    pub reload_request: Option<&'static str>,
    /// How long the server may take to answer `initialize`.
    pub start_timeout: Duration,
    /// How long the first answer to each kind of request may take. A server
    /// prepares there what the later answers reuse.
    pub first_answer_timeout: Duration,
    /// Added to the error when the program cannot be started, such as how to
    /// install it.
    pub install_hint: String,
}

impl ServerSpec {
    fn resolves_workspaces(&self) -> bool {
        self.roots.workspace.is_some()
    }
}

/// The Language Servers module. It opens search results through the Editor
/// module, which it depends on.
#[derive(Default)]
pub struct LanguageServerModule;

impl Module for LanguageServerModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, "Language Servers", Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
    }

    fn works(&self, works: &mut Works) {
        works
            .add::<connection::RunServer>()
            .add::<roots::FindFolders>()
            .add::<roots::ResolveWorkspace>()
            .add::<baseline::KeepBaseline>()
            .add::<places::ReadPlaces>();
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let servers = Rc::new(LanguageServers::new(cx));
        let selected = Rc::new(SelectedServer::default());
        cx.provide(Rc::clone(&servers))?;
        cx.manage(servers.clone());
        cx.observe_documents(servers.clone());
        semantic::contribute(cx, &servers)?;
        occurrences::contribute(cx, &servers)?;
        outline::contribute(cx, Rc::clone(&servers))?;
        let status = Rc::clone(&servers);
        let show = CommandId::literal("language-server.show-status");
        let shown = Rc::clone(&servers);
        cx.command(show.clone(), "Show Analysis Status", move |cx| {
            cx.shell
                .show_view(ViewId::literal(if shown.has_active_project() {
                    "projects.health"
                } else {
                    VIEW_SERVERS
                }));
            Ok(())
        })?;
        cx.status_indicator(
            "status.analysis",
            40,
            Some(StatusAction::Command(show)),
            move |shell| status.status_label(shell),
        );
        cx.view(
            ViewId::literal(VIEW_LOG),
            "Language Server Log",
            ViewLocation::Bottom,
            66,
            Rc::new(ServerLog(Rc::clone(&servers))),
        )?;
        cx.view_on_demand(&ViewId::literal(VIEW_LOG))?;
        let for_log = Rc::clone(&servers);
        cx.register_command(
            CommandDefinition::new(
                CommandId::literal(COMMAND_SHOW_LOG),
                "Show Language Server Log",
                |cx| {
                    cx.shell.show_view(ViewId::literal(VIEW_LOG));
                    Ok(())
                },
            )
            .available_when(move |shell, _, _| {
                for_log
                    .has_log(shell)
                    .then_some(())
                    .ok_or_else(|| "Open a source file served by the active project first".into())
            }),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_TOOLS),
            "show-language-server-log",
            "Show Language Server Log",
            CommandId::literal(COMMAND_SHOW_LOG),
            None,
            61,
        )?;
        cx.view(
            ViewId::literal(VIEW_SERVERS),
            "Language Servers",
            ViewLocation::Bottom,
            40,
            Rc::new(ServersView {
                servers: Rc::clone(&servers),
                selected: Rc::clone(&selected),
            }),
        )?;
        cx.view_on_demand(&ViewId::literal(VIEW_SERVERS))?;
        let (restarted, started) = (Rc::clone(&servers), Rc::clone(&servers));
        let restart = CommandDefinition::new(
            CommandId::literal(COMMAND_RESTART),
            "Restart Language Servers",
            move |cx| {
                restarted.restart(None, cx);
                Ok(())
            },
        )
        .available_when(move |_, _, _| {
            if started.any() {
                Ok(())
            } else {
                Err("No language server has started; open a file that one handles".into())
            }
        });
        cx.register_command(restart)?;
        cx.menu_item(
            MenuId::literal(MENU_TOOLS),
            "restart-language-servers",
            "Restart Language Servers",
            CommandId::literal(COMMAND_RESTART),
            None,
            60,
        )?;
        let (restarted, checked) = (Rc::clone(&servers), Rc::clone(&servers));
        let (chosen, shown) = (Rc::clone(&selected), selected);
        cx.register_command(
            CommandDefinition::new(
                CommandId::literal(COMMAND_RESTART_SERVER),
                "Restart Language Server",
                move |cx| {
                    let server = chosen
                        .resolve(&restarted, cx.args)
                        .ok_or_else(|| CommandError::failed(NO_SERVER_SELECTED))?;
                    match server {
                        RestartTarget::Server(server) => restarted.restart(Some(&server), cx),
                        RestartTarget::Lookup { name, folder } => {
                            restarted.retry_lookup(&name, &folder, cx)
                        }
                    }
                    Ok(())
                },
            )
            .available_when(move |_, _, args| {
                shown
                    .resolve(&checked, args)
                    .map(drop)
                    .ok_or_else(|| NO_SERVER_SELECTED.into())
            }),
        )?;
        cx.context_menu_item(
            MenuContext::ListRow(ViewId::literal(VIEW_SERVERS)),
            "restart-server",
            "Restart Language Server",
            CommandId::literal(COMMAND_RESTART_SERVER),
            None,
            0,
        )?;
        let lists = cx.require_service::<FoundLists>()?;
        let navigation = Rc::new(Navigation::new(Rc::clone(&servers), lists, cx.host()));
        cx.provide(Rc::clone(&navigation))?;
        activate_navigation(cx, navigation)?;
        uses::contribute(cx, Rc::clone(&servers))?;
        let assist = Rc::new(Assist::new(Rc::clone(&servers)));
        cx.provide(Rc::clone(&assist))?;
        cx.manage(assist.clone());
        cx.observe_documents(assist.clone());
        activate_assist(cx, assist)?;
        documentation::contribute(cx, Rc::clone(&servers))?;
        types::contribute(cx, Rc::clone(&servers))?;
        formatting::activate(cx, servers)
    }
}

struct ServerLog(Rc<LanguageServers>);

impl ViewProvider for ServerLog {
    fn content(&self, shell: &Shell) -> ViewContent {
        ViewContent::Text(self.0.log(shell))
    }
}

/// Where this module's Go menu commands start in the editor's context menu, after
/// the Editor module's clipboard commands.
const CONTEXT_GO_ORDER: i32 = 100;
/// Where the Code menu's commands start in the editor's context menu.
const CONTEXT_CODE_ORDER: i32 = 200;

/// Registers the References view and the Go commands and shortcuts.
fn activate_navigation(
    cx: &mut ActivationContext<'_>,
    navigation: Rc<Navigation>,
) -> Result<(), ActivationError> {
    cx.provide(Rc::new(SourceDefinition(CommandId::literal(
        COMMAND_DEFINITION,
    ))))?;
    cx.view(
        ViewId::literal(VIEW_LOCATIONS),
        "References",
        ViewLocation::Bottom,
        45,
        Rc::new(LocationsView(Rc::clone(&navigation))),
    )?;
    cx.view_on_demand(&ViewId::literal(VIEW_LOCATIONS))?;
    navigation::symbol_search::contribute(cx, &navigation)?;
    // The place in the Go menu, what is asked for, and the ids and key of it.
    let commands = [
        (
            200,
            Query::Definition,
            COMMAND_DEFINITION,
            "definition",
            Some("f12"),
        ),
        (
            201,
            Query::Declaration,
            COMMAND_DECLARATION,
            "declaration",
            None,
        ),
        (
            202,
            Query::TypeDefinition,
            COMMAND_TYPE_DEFINITION,
            "type-definition",
            None,
        ),
        (
            203,
            Query::Implementations,
            COMMAND_IMPLEMENTATIONS,
            "implementations",
            None,
        ),
        (
            204,
            Query::References,
            COMMAND_REFERENCES,
            "references",
            Some("shift-f12"),
        ),
        (
            205,
            Query::CallHierarchy,
            COMMAND_CALL_HIERARCHY,
            "call-hierarchy",
            None,
        ),
        (
            102,
            Query::Symbols,
            COMMAND_SYMBOLS,
            "symbols",
            Some("ctrl-shift-o"),
        ),
    ];
    for (index, (order, query, id, item, key)) in commands.into_iter().enumerate() {
        let (searcher, checker) = (Rc::clone(&navigation), Rc::clone(&navigation));
        let served = Rc::clone(&navigation);
        let title = query.title();
        cx.register_command(
            CommandDefinition::new(CommandId::literal(id), title, move |cx| {
                searcher.search(query, cx)
            })
            .available_when(move |shell, _, _| checker.available(shell, query))
            .in_context_when(move |shell, _, _| served.is_served(shell, query)),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_GO),
            item,
            title,
            CommandId::literal(id),
            None,
            order,
        )?;
        if matches!(
            query,
            Query::Definition | Query::References | Query::Symbols
        ) {
            cx.context_menu_item(
                MenuContext::Editor,
                item,
                title,
                CommandId::literal(id),
                None,
                CONTEXT_GO_ORDER + index as i32,
            )?;
        }
        if let Some(key) = key {
            cx.key_binding(key, CommandId::literal(id), None)?;
        }
    }
    let buttons = [
        (COMMAND_WORKSPACE_SYMBOLS, "Go to Symbol", "square-function"),
        (COMMAND_REFERENCES, "Find References", "list-tree"),
    ];
    cx.toolbar_buttons(retrowork_editor::BUTTONS_SEARCH, 510, &buttons)
}

/// Contributes the Code menu, its commands and shortcuts, the same commands
/// in the editor's context menu, and the Assistance view. Nothing here runs
/// unless the user starts it.
fn activate_assist(
    cx: &mut ActivationContext<'_>,
    assist: Rc<Assist>,
) -> Result<(), ActivationError> {
    cx.view(
        ViewId::literal(VIEW_ASSIST),
        "Assistance",
        ViewLocation::Bottom,
        46,
        Rc::new(AssistView(Rc::clone(&assist))),
    )?;
    cx.view_on_demand(&ViewId::literal(VIEW_ASSIST))?;
    cx.menu(MenuId::literal(MENU_CODE), "Code", 160)?;
    // The Documentation pane has the places after Complete.
    let commands = [
        (
            0,
            Action::Complete,
            COMMAND_COMPLETE,
            "complete",
            "ctrl-space",
        ),
        (100, Action::Rename, COMMAND_RENAME, "rename", "f2"),
        (
            101,
            Action::CodeActions,
            COMMAND_CODE_ACTIONS,
            "code-actions",
            "alt-enter",
        ),
    ];
    for (order, action, id, item, key) in commands {
        let (runner, checker) = (Rc::clone(&assist), Rc::clone(&assist));
        let served = Rc::clone(&assist);
        let title = action.title();
        cx.register_command(
            CommandDefinition::new(CommandId::literal(id), title, move |cx| {
                runner.run(action, cx)
            })
            .available_when(move |shell, _, _| checker.available(shell, action))
            .in_context_when(move |shell, _, _| served.is_served(shell, action)),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_CODE),
            item,
            title,
            CommandId::literal(id),
            None,
            order,
        )?;
        cx.context_menu_item(
            MenuContext::Editor,
            item,
            title,
            CommandId::literal(id),
            None,
            CONTEXT_CODE_ORDER + order,
        )?;
        cx.key_binding(key, CommandId::literal(id), None)?;
    }
    let replace = CommandId::literal(COMMAND_REPLACE);
    let (runner, checker) = (Rc::clone(&assist), Rc::clone(&assist));
    let title = "Replace Structurally…";
    cx.register_command(
        CommandDefinition::new(replace.clone(), title, move |cx| {
            runner.run(Action::Replace, cx)
        })
        .available_when(move |shell, _, _| checker.available(shell, Action::Replace)),
    )?;
    cx.menu_item(
        MenuId::literal(MENU_CODE),
        "replace",
        title,
        replace,
        None,
        103,
    )?;
    let organize = Action::OrganizeImports;
    let (runner, checker) = (Rc::clone(&assist), Rc::clone(&assist));
    cx.register_command(
        CommandDefinition::new(
            CommandId::literal(COMMAND_ORGANIZE_IMPORTS),
            organize.title(),
            move |cx| runner.run(organize, cx),
        )
        .available_when(move |shell, _, _| checker.available(shell, organize))
        .hide_when_unavailable(),
    )?;
    cx.menu_item(
        MenuId::literal(MENU_CODE),
        "organize-imports",
        organize.title(),
        CommandId::literal(COMMAND_ORGANIZE_IMPORTS),
        None,
        102,
    )?;
    let (undoer, checker) = (Rc::clone(&assist), assist);
    cx.register_command(
        CommandDefinition::new(
            CommandId::literal(COMMAND_UNDO_EDIT),
            "Undo Language Edit",
            move |cx| undoer.undo(cx),
        )
        .available_when(move |_, _, _| checker.can_undo())
        .in_context_when_available(),
    )?;
    cx.menu_item(
        MenuId::literal(MENU_CODE),
        "undo-edit",
        "Undo Language Edit",
        CommandId::literal(COMMAND_UNDO_EDIT),
        None,
        300,
    )?;
    cx.context_menu_item(
        MenuContext::Editor,
        "undo-edit",
        "Undo Language Edit",
        CommandId::literal(COMMAND_UNDO_EDIT),
        None,
        CONTEXT_CODE_ORDER + 150,
    )?;
    for (command, words) in [
        (COMMAND_COMPLETE, &["suggest"] as &[_]),
        (COMMAND_RENAME, &["refactor"] as &[_]),
        (
            COMMAND_REPLACE,
            &["refactor", "rule", "pattern", "ssr"] as &[_],
        ),
        (COMMAND_CODE_ACTIONS, &["quick fix", "refactor"] as &[_]),
        (COMMAND_ORGANIZE_IMPORTS, &["sort", "use"] as &[_]),
    ] {
        cx.command_keywords(&CommandId::literal(command), words)?;
    }
    Ok(())
}

/// Why Restart Language Server cannot run.
const NO_SERVER_SELECTED: &str = "Select a server in Language Servers";

/// The server selected in the Language Servers view, by name and folder, so
/// that the selection follows the server when the list changes.
#[derive(Default)]
struct SelectedServer(RefCell<Option<(String, PathBuf)>>);

enum RestartTarget {
    Server(ServerStatus),
    Lookup { name: String, folder: PathBuf },
}

impl SelectedServer {
    /// A recovery action can name its server without changing the selected row.
    fn resolve(&self, servers: &LanguageServers, args: Option<&Value>) -> Option<RestartTarget> {
        let Some(args) = args else {
            return self.current(servers).map(RestartTarget::Server);
        };
        let name = args.get("name")?.as_str()?;
        let root = Path::new(args.get("root")?.as_str()?);
        if args.get("workspaceLookup").and_then(Value::as_bool) == Some(true) {
            return servers
                .has_failed_lookup(name, root)
                .then(|| RestartTarget::Lookup {
                    name: name.to_owned(),
                    folder: root.to_owned(),
                });
        }
        servers
            .servers()
            .into_iter()
            .find(|server| server.is(name, root))
            .map(RestartTarget::Server)
    }

    /// The selected server and its row, if it is still listed.
    fn row(&self, servers: &LanguageServers) -> Option<(usize, ServerStatus)> {
        let selected = self.0.borrow();
        let (name, root) = selected.as_ref()?;
        (servers.servers().into_iter().enumerate()).find(|(_, server)| server.is(name, root))
    }

    /// The selected server, if it is still listed.
    fn current(&self, servers: &LanguageServers) -> Option<ServerStatus> {
        self.row(servers).map(|(_, server)| server)
    }
}

/// Lists every server with its folder, state and documents. Selecting a row
/// chooses the server that Restart Language Server restarts.
struct ServersView {
    servers: Rc<LanguageServers>,
    selected: Rc<SelectedServer>,
}

impl ViewProvider for ServersView {
    fn content(&self, _shell: &Shell) -> ViewContent {
        let rows: Vec<TableRow> = (self.servers.servers().into_iter())
            .map(|server| TableRow {
                kind: None,
                tone: match server.state {
                    ServerState::Starting => Tone::Muted,
                    ServerState::Ready => Tone::Normal,
                    ServerState::Failed(_) => Tone::Error,
                },
                cells: vec![
                    server.name,
                    server.root.display().to_string(),
                    server.state.to_string(),
                    server.documents.to_string(),
                    server.restarts.to_string(),
                ],
            })
            .collect();
        ViewContent::Table(TableModel {
            columns: vec![
                TableColumn::new("Server", Some(140.)),
                TableColumn::new("Folder", Some(320.)).keeping_end(),
                TableColumn::new("State", None),
                TableColumn::new("Documents", Some(90.)),
                TableColumn::new("Restarts", Some(80.)),
            ],
            summary: match rows.len() {
                0 => "No language server is running. Open a source file to start one.".into(),
                count => counted(count, "server"),
            },
            rows: Rc::new(rows),
            selected: self.selected.row(&self.servers).map(|(row, _)| row),
            filter: None,
        })
    }

    fn handle(&self, event: ViewEvent, _: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let ViewEvent::RowSelect(row) = event {
            let server = self.servers.servers().into_iter().nth(row);
            *self.selected.0.borrow_mut() = server.map(|server| (server.name, server.root));
        }
        Ok(())
    }
}
