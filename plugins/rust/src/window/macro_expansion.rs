//! Requests macro expansions from rust-analyzer and opens read-only snapshots.

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
};

use retrowork_language_server::{LanguageServers, MENU_CODE, RequestError, RequestHandle};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    DocumentFactory, DocumentId, DocumentKind, MenuId, OpenRequest, OpenedDocument, Shell,
    SourceModel, TextPoint, ViewContent, ViewProvider,
};
use retrowork_projects::ProjectWorkspace;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::window::policy::Policy;

const COMMAND: &str = "rust.expand-macro";
const KIND: &str = "rust.macro-expansion";
const METHOD: &str = "rust-analyzer/expandMacro";
const POLICY_DISABLED: &str = "Procedural macros are disabled by project policy.";
const EXPANDING: &str = "Expanding macro with rust-analyzer…";
const ERROR_HEADER: &str = "Expansion had errors:";

#[derive(Deserialize)]
struct ExpandedMacro {
    name: String,
    expansion: String,
}

/// The source version at the requested position. Revisions advance even
/// when undo returns the document to its original text.
struct Origin {
    document: DocumentId,
    path: PathBuf,
    /// The folder of its package.
    package: PathBuf,
    revision: u64,
    point: TextPoint,
}

impl Origin {
    fn is_current(&self, shell: &Shell) -> bool {
        shell
            .document(self.document)
            .and_then(|doc| doc.provider.analysis_session())
            .is_some_and(|session| {
                session.revision() == self.revision && session.path() == self.path
            })
    }

    fn label(&self) -> String {
        let path = (self.package.parent())
            .and_then(|parent| self.path.strip_prefix(parent).ok())
            .unwrap_or(&self.path);
        format!("{}:{}", path.display(), self.point.line)
    }
}

/// An expansion or server report has no file, edit session or analysis session.
struct Snapshot {
    origin: Origin,
    text: Arc<str>,
    report: bool,
}

impl ViewProvider for Snapshot {
    fn subject(&self) -> Option<PathBuf> {
        Some(self.origin.path.clone())
    }

    fn reopen_with_session(&self) -> bool {
        false
    }

    fn content(&self, shell: &Shell) -> ViewContent {
        let message = match (self.report, self.origin.is_current(shell)) {
            (false, true) => "Macro expansion · Read-only",
            (false, false) => "Stale macro expansion · Read-only",
            (true, true) => "Macro report · Read-only · May contain diagnostics and generated Rust",
            (true, false) => {
                "Stale macro report · Read-only · May contain diagnostics and generated Rust"
            }
        };
        ViewContent::Source(SourceModel {
            text: Arc::clone(&self.text),
            editing: None,
            reveal: None,
            message: message.into(),
            actions: Vec::new(),
            language: (!self.report).then_some("rust"),
            style: Default::default(),
        })
    }
}

struct Expansions {
    servers: Rc<LanguageServers>,
    projects: Rc<ProjectWorkspace>,
    pending: Cell<Option<RequestHandle>>,
    sequence: Cell<u64>,
    opening: RefCell<Option<(String, OpenedDocument)>>,
}

impl Expansions {
    fn proc_macros(&self, origin: &Origin) -> bool {
        (self.projects.project_for_package("cargo", &origin.package))
            .is_some_and(|project| Policy::at(&self.projects, &project.root).proc_macros)
    }

    /// Finds the loaded source and analyzer position needed to submit an expansion.
    fn target(&self, shell: &Shell) -> Result<(Origin, lsp_types::Position), String> {
        let doc = shell
            .active_document()
            .filter(|doc| {
                doc.backing_file()
                    .is_some_and(|path| path.extension().is_some_and(|ext| ext == "rs"))
            })
            .ok_or("Open a Rust source file to expand a macro")?;
        let session = doc
            .provider
            .analysis_session()
            .ok_or("Wait for the Rust source to load")?;
        self.servers
            .analysis_epoch(doc.id, METHOD)
            .map_err(|error| error.to_string())?;
        let position = self.servers.document_position(shell, doc.id);
        let ((_, position), package) = (position.zip(self.servers.folder(doc.id)))
            .ok_or("rust-analyzer has no position for this document")?;
        let origin = Origin {
            document: doc.id,
            path: session.path(),
            package,
            revision: session.revision(),
            point: session.cursor(),
        };
        Ok((origin, position))
    }

    fn expand(self: &Rc<Self>, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (origin, position) = self.target(cx.shell).map_err(CommandError::failed)?;
        let proc_macros = self.proc_macros(&origin);
        if let Some(previous) = self.pending.take() {
            self.servers.cancel(&previous);
        }
        let weak = Rc::downgrade(self);
        let request = self
            .servers
            .request(
                cx.shell,
                origin.document,
                METHOD,
                |identifier| json!({ "textDocument": identifier, "position": position }),
                move |result, cx| {
                    if let Some(expansions) = weak.upgrade() {
                        expansions.pending.take();
                        expansions.show(origin, proc_macros, result, cx);
                    }
                },
            )
            .map_err(|error| CommandError::failed(error.to_string()))?;
        self.pending.set(Some(request));
        cx.shell.set_status(EXPANDING);
        Ok(())
    }

    fn show(
        &self,
        origin: Origin,
        proc_macros: bool,
        result: Result<Value, RequestError>,
        cx: &mut CommandContext<'_>,
    ) {
        if cx.shell.active_document().map(|doc| doc.id) != Some(origin.document) {
            if cx.shell.status() == EXPANDING {
                cx.shell
                    .set_status("Macro expansion cancelled after leaving the source");
            }
            return;
        }
        if !origin.is_current(cx.shell) || proc_macros != self.proc_macros(&origin) {
            cx.shell
                .set_status("Source or project policy changed. Run Expand Macro again.");
            return;
        }
        let answer = match result {
            Ok(value) => parse_answer(value, proc_macros),
            Err(error) => Err(error.to_string()),
        };
        let expanded = match answer {
            Ok(expanded) => expanded,
            Err(reason) => {
                cx.shell.set_status(reason);
                return;
            }
        };
        let location = origin.label();
        // The server embeds diagnostics and any generated Rust in one string.
        // A diagnostic can itself contain blank lines and Rust examples.
        let report = expanded.expansion.starts_with(ERROR_HEADER);
        let label = if report {
            "rust-analyzer macro report for"
        } else {
            "Expansion of"
        };
        let sequence = self.sequence.get() + 1;
        self.sequence.set(sequence);
        let resource = sequence.to_string();
        self.opening.replace(Some((
            resource.clone(),
            OpenedDocument {
                title: format!("{label} {} · {location}", expanded.name),
                provider: Rc::new(Snapshot {
                    origin,
                    text: Arc::from(expanded.expansion),
                    report,
                }),
            },
        )));
        cx.shell
            .open_document(DocumentKind::literal(KIND), resource);
        if report {
            let status = format!("{ERROR_HEADER} See the rust-analyzer report.");
            cx.shell.set_status(with_policy(status, proc_macros));
        } else {
            cx.shell.set_status("Macro expansion ready");
        }
    }
}

/// A null reply can mean an unresolved call or disabled procedural macros.
fn parse_answer(value: Value, proc_macros: bool) -> Result<ExpandedMacro, String> {
    serde_json::from_value::<Option<ExpandedMacro>>(value)
        .map_err(|error| format!("Invalid macro expansion from rust-analyzer: {error}"))?
        .ok_or_else(|| {
            with_policy(
                "No macro expansion at the cursor. Place the cursor on an expandable macro call."
                    .into(),
                proc_macros,
            )
        })
}

fn with_policy(reason: String, proc_macros: bool) -> String {
    if proc_macros {
        reason
    } else {
        format!("{reason} {POLICY_DISABLED}")
    }
}

impl DocumentFactory for Expansions {
    fn open(
        &self,
        request: &OpenRequest<'_>,
        _: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        self.opening
            .borrow_mut()
            .take_if(|(key, _)| key == request.resource)
            .map(|(_, document)| document)
            .ok_or_else(|| CommandError::failed("Run Expand Macro from the Rust source"))
    }
}

pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    servers: &Rc<LanguageServers>,
    projects: &Rc<ProjectWorkspace>,
) -> Result<(), ActivationError> {
    let expansions = Rc::new(Expansions {
        servers: servers.clone(),
        projects: projects.clone(),
        pending: Cell::default(),
        sequence: Cell::default(),
        opening: RefCell::default(),
    });
    cx.document_factory(DocumentKind::literal(KIND), expansions.clone())?;
    let command = CommandId::literal(COMMAND);
    let availability = expansions.clone();
    cx.register_command(
        CommandDefinition::new(command.clone(), "Expand Macro", move |cx| {
            expansions.expand(cx)
        })
        .available_when(move |shell, _, _| availability.target(shell).map(drop)),
    )?;
    cx.menu_item(
        MenuId::literal(MENU_CODE),
        "expand-macro",
        "Expand Macro",
        command.clone(),
        None,
        104,
    )?;
    cx.key_binding("ctrl-alt-m", command, None)
}
