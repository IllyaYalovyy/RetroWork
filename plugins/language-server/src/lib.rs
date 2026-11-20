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
//! crashes, refuses to start or does not answer in time is reported in the
//! Output with the reason and stays stopped until the user restarts it with
//! **Tools > Restart Language Servers**. The **Language Servers** view lists
//! every server with its folder, state and number of documents.
//!
//! Other modules send requests with [`LanguageServers::request`] and withdraw
//! them with [`LanguageServers::cancel`]. Answers that arrive for withdrawn
//! requests, for an earlier process of a restarted server, or after the
//! document changed are never applied to the current text.

mod connection;
mod servers;

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use retrowork_platform::{
    ActivationContext, ActivationError, CommandDefinition, CommandId, MenuId, Module,
    ModuleManifest, Shell, TableColumn, TableModel, TableRow, Tone, ViewContent, ViewId,
    ViewLocation, ViewProvider, core::MENU_TOOLS,
};
use semver::Version;
use serde_json::Value;

pub use servers::{
    LanguageServers, MAX_PENDING_REQUESTS, RequestError, RequestHandle, ServerState, ServerStatus,
};

/// Module id that adapter modules depend on.
pub const MODULE_ID: &str = "retrowork.language-server";

/// Restarts every language server (Tools > Restart Language Servers).
pub const COMMAND_RESTART: &str = "language-server.restart";

/// Id of the Language Servers view in the bottom dock.
pub const VIEW_SERVERS: &str = "language-server.servers";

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
    pub args: Vec<String>,
    /// Sent with `initialize` as the server's initialization options.
    pub initialization_options: Value,
    /// The folder the server analyses for a file, such as its project root.
    /// `None` means no server handles the file. Called on the UI thread when a
    /// document first opens, so it may look at file metadata but must not
    /// read files.
    pub root: fn(&Path) -> Option<PathBuf>,
    /// How long the server may take to answer `initialize`.
    pub start_timeout: Duration,
    /// Added to the error when the program cannot be started, such as how to
    /// install it.
    pub install_hint: String,
}

/// The Language Servers module. It needs no other module.
#[derive(Default)]
pub struct LanguageServerModule;

impl Module for LanguageServerModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(
            MODULE_ID,
            "Language Servers",
            Version::parse(env!("CARGO_PKG_VERSION")).expect("crate version is semver"),
        )
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let servers = Rc::new(LanguageServers::new(cx));
        cx.provide(Rc::clone(&servers))?;
        cx.manage(servers.clone());
        cx.observe_documents(servers.clone());
        cx.view(
            ViewId::literal(VIEW_SERVERS),
            "Language Servers",
            ViewLocation::Bottom,
            40,
            Rc::new(ServersView(Rc::clone(&servers))),
        )?;
        let restarted = Rc::clone(&servers);
        let restart = CommandDefinition::new(
            CommandId::literal(COMMAND_RESTART),
            "Restart Language Servers",
            move |cx| {
                restarted.restart(cx);
                Ok(())
            },
        )
        .available_when(move |_, _, _| {
            if servers.any() {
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
        )
    }
}

/// Lists every server with its folder, state and documents.
struct ServersView(Rc<LanguageServers>);

impl ViewProvider for ServersView {
    fn content(&self, _shell: &Shell) -> ViewContent {
        let rows: Vec<TableRow> = (self.0.servers().into_iter())
            .map(|server| TableRow {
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
        let column = |title: &str, width: Option<f32>| TableColumn {
            title: title.into(),
            width,
        };
        ViewContent::Table(TableModel {
            columns: vec![
                column("Server", Some(140.)),
                column("Folder", Some(320.)),
                column("State", None),
                column("Documents", Some(90.)),
                column("Restarts", Some(80.)),
            ],
            summary: match rows.len() {
                0 => "No language server is running. Open a source file to start one.".into(),
                1 => "1 server".into(),
                count => format!("{count} servers"),
            },
            rows: Rc::new(rows),
            selected: None,
            filter: None,
        })
    }
}
