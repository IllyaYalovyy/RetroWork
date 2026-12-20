//! A live document-symbol tree for the active source editor.

use std::{
    cell::{Cell, RefCell},
    cmp::Reverse,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use lsp_types::Position;
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    DocumentId, DocumentObserver, Followed, MenuId, Shell, TreeModel, TreeNode, ViewContent,
    ViewEvent, ViewId, ViewLocation, ViewProvider, core::MENU_VIEW,
    document_session::DocumentSession,
};

use crate::{
    LanguageServers, RequestError, RequestHandle,
    navigation::active_session,
    symbols::{self, Symbol},
    text,
};

const VIEW: &str = "language-server.outline";
const COMMAND: &str = "language-server.show-outline";
const REFRESH_DELAY: Duration = Duration::from_millis(180);
const LOADING: &str = "Updating document symbols…";
const UNSERVED: &str = "No language server";

/// Registers the pane and the View menu command that hides or shows it without
/// moving editor focus.
pub(crate) fn contribute(
    cx: &mut ActivationContext<'_>,
    servers: Rc<LanguageServers>,
) -> Result<(), ActivationError> {
    let outline = Rc::new(Outline {
        servers,
        next: Cell::new(0),
        active: Rc::default(),
    });
    cx.observe_documents(outline.clone());
    cx.view(
        ViewId::literal(VIEW),
        "Outline",
        ViewLocation::LeftLower,
        90,
        outline,
    )?;
    cx.register_command(CommandDefinition::new(
        CommandId::literal(COMMAND),
        "Outline",
        |cx| {
            if cx.shell.is_view_shown(VIEW) {
                cx.shell.set_dock_visible(ViewLocation::LeftLower, false);
            } else {
                cx.shell.show_view(ViewId::literal(VIEW));
            }
            Ok(())
        },
    ))?;
    cx.menu_item(
        MenuId::literal(MENU_VIEW),
        "outline",
        "Outline",
        CommandId::literal(COMMAND),
        None,
        90,
    )?;
    cx.key_binding("ctrl-alt-u", CommandId::literal(COMMAND), None)
}

/// The source and analysis state a request or its result belongs to.
#[derive(PartialEq, Eq)]
struct Source {
    document: DocumentId,
    path: PathBuf,
    revision: u64,
    epoch: (u64, u64),
}

enum Phase {
    Debounce(Instant),
    Waiting(RequestHandle),
    Ready(Vec<Symbol>),
    Unavailable(String),
}

struct Active {
    source: Source,
    /// Identifies the rows even across a tab round trip to identical text.
    serial: u64,
    phase: Phase,
}

struct Outline {
    servers: Rc<LanguageServers>,
    next: Cell<u64>,
    active: Rc<RefCell<Option<Active>>>,
}

fn source(servers: &LanguageServers, shell: &Shell) -> Result<(Source, DocumentSession), String> {
    let (document, session) = active_session(shell).map_err(|_| {
        if shell.active_document().is_some() {
            UNSERVED.to_owned()
        } else {
            "Open a source file to see its outline".into()
        }
    })?;
    let epoch = servers
        .analysis_epoch(document, symbols::METHOD)
        .map_err(|error| match error {
            RequestError::NotServed => UNSERVED.into(),
            RequestError::Loading(_) => "Waiting for language analysis…".into(),
            RequestError::Unsupported { .. } => {
                "This server does not support document symbols".into()
            }
            other => other.to_string(),
        })?;
    let source = Source {
        document,
        path: session.path(),
        revision: session.revision(),
        epoch,
    };
    Ok((source, session))
}

impl DocumentObserver for Outline {
    fn documents_changed(&self, shell: &Shell) {
        let target = shell
            .is_view_shown(VIEW)
            .then(|| source(&self.servers, shell).ok().map(|(source, _)| source))
            .flatten();
        let mut slot = self.active.borrow_mut();
        if slot.as_ref().map(|active| &active.source) != target.as_ref() {
            if let Some(old) = slot.take()
                && let Phase::Waiting(request) = old.phase
            {
                self.servers.cancel(&request);
            }
            if let Some(source) = target {
                let serial = self.next.get() + 1;
                self.next.set(serial);
                *slot = Some(Active {
                    source,
                    serial,
                    phase: Phase::Debounce(Instant::now() + REFRESH_DELAY),
                });
            }
        }
        let Some(active) = slot.as_mut() else { return };
        let Phase::Debounce(deadline) = active.phase else {
            return;
        };
        let document = active.source.document;
        if Instant::now() < deadline {
            self.servers.wake_observers_at(document, deadline);
            return;
        }

        let slot = Rc::downgrade(&self.active);
        let servers = Rc::downgrade(&self.servers);
        let serial = active.serial;
        let request = self.servers.probe(
            shell,
            document,
            symbols::METHOD,
            symbols::params,
            move |result, cx| {
                let (Some(slot), Some(servers)) = (slot.upgrade(), servers.upgrade()) else {
                    return;
                };
                let mut slot = slot.borrow_mut();
                let Some(active) = slot.as_mut().filter(|active| active.serial == serial) else {
                    return;
                };
                if !cx.shell.is_view_shown(VIEW)
                    || !source(&servers, cx.shell).is_ok_and(|(source, _)| source == active.source)
                {
                    return;
                }
                active.phase = match result {
                    Ok(value) => match symbols::decode(value, &active.source.path) {
                        Ok(mut symbols) => {
                            symbols.retain(|symbol| symbol.path == active.source.path);
                            Phase::Ready(symbols)
                        }
                        Err(_) => {
                            Phase::Unavailable("The server sent invalid document symbols".into())
                        }
                    },
                    Err(RequestError::Outdated | RequestError::Loading(_)) => {
                        Phase::Debounce(Instant::now() + REFRESH_DELAY)
                    }
                    Err(error) => Phase::Unavailable(error.to_string()),
                };
            },
        );
        active.phase = match request {
            Ok(request) => Phase::Waiting(request),
            Err(RequestError::Busy(_)) => {
                let deadline = Instant::now() + REFRESH_DELAY;
                self.servers.wake_observers_at(document, deadline);
                Phase::Debounce(deadline)
            }
            Err(error) => Phase::Unavailable(error.to_string()),
        };
    }
}

impl Active {
    fn row_id(&self, index: usize) -> String {
        format!("{}.{}", self.serial, index)
    }

    /// Builds the tree in server order. Symbol branches stay open so their
    /// rows can navigate to the parent item as well as to its children.
    fn nodes(&self, symbols: &[Symbol], depth: usize, index: &mut usize) -> Vec<TreeNode> {
        let mut nodes = Vec::new();
        while let Some(symbol) = symbols.get(*index).filter(|symbol| symbol.depth == depth) {
            let id = self.row_id(*index);
            *index += 1;
            nodes.push(TreeNode {
                status: None,
                kind: None,
                id,
                label: symbol.name.clone(),
                children: self.nodes(symbols, depth + 1, index),
                is_folder: false,
                expanded: true,
            });
        }
        nodes
    }
}

/// Chooses the deepest reported range containing the caret. LSP ranges end
/// immediately before their end position.
fn containing(symbols: &[Symbol], caret: Position) -> Option<usize> {
    symbols
        .iter()
        .enumerate()
        .filter(|(_, symbol)| symbol.range.start <= caret && caret < symbol.range.end)
        .max_by_key(|(_, symbol)| (symbol.depth, symbol.range.start, Reverse(symbol.range.end)))
        .map(|(index, _)| index)
}

fn tree(empty_hint: impl Into<String>) -> ViewContent {
    ViewContent::Tree(TreeModel {
        empty_hint: empty_hint.into(),
        ..TreeModel::default()
    })
}

impl ViewProvider for Outline {
    fn content(&self, shell: &Shell) -> ViewContent {
        let (source, session) = match source(&self.servers, shell) {
            Ok(target) => target,
            Err(message) => return tree(message),
        };
        let slot = self.active.borrow();
        let Some(active) = slot.as_ref().filter(|active| active.source == source) else {
            return tree(LOADING);
        };
        match &active.phase {
            Phase::Ready(symbols) => {
                let cursor = session.cursor();
                let encoding = self.servers.encoding(source.document);
                let caret = text::position(&session.text(), cursor, encoding);
                ViewContent::Tree(TreeModel {
                    roots: active.nodes(symbols, 0, &mut 0),
                    selected: containing(symbols, caret).map(|index| active.row_id(index)),
                    follows: Some(Followed::Caret(cursor)),
                    empty_hint: "No document symbols".into(),
                    ..TreeModel::default()
                })
            }
            Phase::Unavailable(message) => tree(message),
            _ => tree(LOADING),
        }
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (ViewEvent::TreeSelect(id) | ViewEvent::TreeActivate(id)) = event else {
            return Ok(());
        };
        let Ok((source, session)) = source(&self.servers, cx.shell) else {
            return Ok(());
        };
        let slot = self.active.borrow();
        let Some(active) = slot.as_ref().filter(|active| active.source == source) else {
            return Ok(());
        };
        let Phase::Ready(symbols) = &active.phase else {
            return Ok(());
        };
        let Some(index) = id
            .split_once('.')
            .and_then(|(_, index)| index.parse::<usize>().ok())
            .filter(|&index| active.row_id(index) == id)
        else {
            return Ok(());
        };
        if let Some(symbol) = symbols.get(index) {
            let point = text::point(
                Some(&session.text()),
                symbol.selection,
                self.servers.encoding(source.document),
            );
            cx.shell
                .trace_mut()
                .record("outline.revealed", &symbol.name);
            retrowork_editor::open_source(cx.shell, &source.path, point);
        }
        Ok(())
    }
}
