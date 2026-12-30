//! A live document-symbol tree for the active source editor.

use std::{
    cell::{Cell, RefCell},
    cmp::Reverse,
    rc::Rc,
    time::{Duration, Instant},
};

use lsp_types::{Position, SymbolKind};
use retrowork_platform::{
    ActivationContext, ActivationError, Choice, CommandContext, CommandDefinition, CommandError,
    CommandId, DocumentObserver, Followed, MenuId, NameKind, RowKind, Setting, SettingDefinition,
    Settings, Shell, TreeModel, TreeNode, ViewContent, ViewEvent, ViewId, ViewLocation,
    ViewProvider, core::MENU_VIEW,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    LanguageServers, RequestError, RequestHandle, text,
    window::{
        source::Source,
        symbols::{self, Symbol},
    },
};

const VIEW: &str = "language-server.outline";
const COMMAND: &str = "language-server.show-outline";
/// Chooses the order of the symbols. Argument: `order`, a value of the setting.
const COMMAND_ORDER: &str = "language-server.outline-order";
const ORDER_SETTING: &str = "editor.outline-order";
const REFRESH_DELAY: Duration = Duration::from_millis(180);
const LOADING: &str = "Updating document symbols…";
const PURPOSE: &str = "its outline";

/// The order of the symbols that belong to the same parent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Order {
    /// As in the text.
    #[default]
    Source,
    /// By name.
    Name,
    /// Types before functions, each kind by name.
    Kind,
}

impl Order {
    const ALL: [Self; 3] = [Self::Source, Self::Name, Self::Kind];

    fn label(self) -> &'static str {
        match self {
            Self::Source => "As in the Text",
            Self::Name => "By Name",
            Self::Kind => "By Kind",
        }
    }
}

/// Registers the pane and the View menu command that hides or shows it without
/// moving editor focus.
pub(crate) fn contribute(
    cx: &mut ActivationContext<'_>,
    servers: Rc<LanguageServers>,
) -> Result<(), ActivationError> {
    let orders = Order::ALL.map(|order| (order, order.label()));
    let order = SettingDefinition::new(
        ORDER_SETTING,
        Order::default(),
        "The order of the symbols in Outline.",
    );
    let order = Rc::new(cx.setting(order.one_of(orders))?);
    contribute_order(cx, order.clone())?;
    let outline = Rc::new(Outline {
        servers,
        next: Cell::new(0),
        active: Rc::default(),
        order,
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
        100,
    )?;
    cx.key_binding("ctrl-alt-u", CommandId::literal(COMMAND), None)
}

/// Registers the command that sorts the symbols, with a button in the pane.
fn contribute_order(
    cx: &mut ActivationContext<'_>,
    current: Rc<Setting<Order>>,
) -> Result<(), ActivationError> {
    let settings = cx.require_service::<Settings>()?;
    let command = CommandId::literal(COMMAND_ORDER);
    cx.register_command(
        CommandDefinition::new(command.clone(), "Sort Outline", move |cx| {
            let order = (cx.args.and_then(|args| args.get("order")).cloned())
                .and_then(|order| serde_json::from_value::<Order>(order).ok())
                .ok_or_else(|| CommandError::InvalidArguments("unknown order".into()))?;
            (settings.set_user(ORDER_SETTING, &order, cx.shell)).map_err(CommandError::failed)
        })
        .requires_arguments()
        .choices(move |_, _| {
            (Order::ALL.into_iter())
                .map(|order| Choice {
                    id: json!(order).as_str().unwrap_or_default().to_owned(),
                    label: order.label().into(),
                    args: json!({ "order": order }),
                    selected: current.get() == order,
                    unavailable: None,
                })
                .collect()
        }),
    )?;
    cx.command_keywords(&command, &["alphabetical", "order", "symbols"])?;
    cx.view_action(
        ViewId::literal(VIEW),
        "arrow-down-narrow-wide",
        command,
        None,
        0,
    )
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
    order: Rc<Setting<Order>>,
}

impl DocumentObserver for Outline {
    fn documents_changed(&self, shell: &Shell) {
        let target = shell
            .is_view_shown(VIEW)
            .then(|| Source::active(&self.servers, shell, symbols::METHOD, PURPOSE).ok())
            .flatten()
            .map(|(source, _)| source);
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
                let now = Source::active(&servers, cx.shell, symbols::METHOD, PURPOSE);
                if !cx.shell.is_view_shown(VIEW)
                    || !now.is_ok_and(|(source, _)| source == active.source)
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
                    // A server that just started may answer the next time.
                    Err(
                        RequestError::Outdated
                        | RequestError::Loading(_)
                        | RequestError::TimedOut(_),
                    ) => Phase::Debounce(Instant::now() + REFRESH_DELAY),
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

    /// Builds the tree. Symbol branches stay open so their rows can navigate
    /// to the parent item as well as to its children.
    fn nodes(
        &self,
        symbols: &[Symbol],
        depth: usize,
        index: &mut usize,
        order: Order,
    ) -> Vec<TreeNode> {
        let mut nodes = Vec::new();
        while let Some(symbol) = symbols.get(*index).filter(|symbol| symbol.depth == depth) {
            let id = self.row_id(*index);
            *index += 1;
            let kind = name_kind(symbol.kind);
            let node = TreeNode {
                children: self.nodes(symbols, depth + 1, index, order),
                expanded: true,
                detail: symbol.detail.clone().filter(|detail| !detail.is_empty()),
                ..TreeNode::leaf(id, &*symbol.name)
            };
            nodes.push((kind, node.of_kind(RowKind::Name(kind))));
        }
        if order != Order::Source {
            nodes.sort_by_cached_key(|(kind, node)| {
                let kind = (order == Order::Kind).then_some(*kind);
                (kind, node.label.to_lowercase())
            });
        }
        nodes.into_iter().map(|(_, node)| node).collect()
    }
}

/// What a symbol is, in the words of the IDE. Servers for Rust report traits as
/// interfaces and implementations as objects.
pub(crate) fn name_kind(kind: SymbolKind) -> NameKind {
    match kind {
        SymbolKind::MODULE | SymbolKind::NAMESPACE | SymbolKind::PACKAGE => NameKind::Module,
        SymbolKind::STRUCT | SymbolKind::CLASS => NameKind::Struct,
        SymbolKind::ENUM => NameKind::Enum,
        SymbolKind::ENUM_MEMBER => NameKind::Variant,
        SymbolKind::INTERFACE => NameKind::Trait,
        SymbolKind::TYPE_PARAMETER => NameKind::Type,
        SymbolKind::OBJECT => NameKind::Implementation,
        SymbolKind::CONSTANT => NameKind::Constant,
        SymbolKind::FUNCTION => NameKind::Function,
        SymbolKind::METHOD | SymbolKind::CONSTRUCTOR => NameKind::Method,
        SymbolKind::FIELD | SymbolKind::PROPERTY => NameKind::Field,
        SymbolKind::VARIABLE => NameKind::Variable,
        _ => NameKind::Other,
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
        let source = Source::active(&self.servers, shell, symbols::METHOD, PURPOSE);
        let (source, session) = match source {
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
                    roots: active.nodes(symbols, 0, &mut 0, self.order.get()),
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
        let source = Source::active(&self.servers, cx.shell, symbols::METHOD, PURPOSE);
        let Ok((source, session)) = source else {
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
                symbol.selection.start,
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
