//! A live document-symbol tree for the active source editor.

use std::{
    cell::{Cell, Ref, RefCell},
    cmp::Reverse,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use lsp_types::SymbolKind;
use retrowork_platform::{
    ActivationContext, ActivationError, Choice, CommandContext, CommandDefinition, CommandError,
    CommandId, DocumentId, DocumentObserver, Followed, MenuId, NameKind, RowKind, Setting,
    SettingDefinition, Settings, Shell, TextPoint, TreeModel, TreeNode, ViewContent, ViewEvent,
    ViewId, ViewLocation, ViewProvider,
    core::MENU_VIEW,
    document_session::{DocumentSession, FollowedPlaces},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use similar::{Algorithm, capture_diff_slices};

use crate::{
    LanguageServers, RequestError, RequestHandle, text,
    window::{
        navigation::active_session,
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
    let outline = Rc::new_cyclic(|this| Outline {
        this: this.clone(),
        servers,
        next: Cell::default(),
        next_row: Cell::default(),
        active: RefCell::default(),
        known: RefCell::default(),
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
    Done,
    Unavailable(String),
}

/// The question about the text as it is now.
struct Active {
    source: Source,
    /// Tells apart questions about the same text.
    serial: u64,
    phase: Phase,
}

/// The symbols that the server named last. They are shown until it names those of a
/// newer text.
struct Known {
    document: DocumentId,
    path: PathBuf,
    symbols: Vec<Symbol>,
    /// The row of each symbol. One that is in the next answer too keeps its row.
    rows: Vec<u64>,
    /// Where each symbol begins and ends in the text as it is now.
    ranges: FollowedPlaces,
    /// Where its name is.
    names: FollowedPlaces,
}

struct Outline {
    this: Weak<Self>,
    servers: Rc<LanguageServers>,
    next: Cell<u64>,
    next_row: Cell<u64>,
    active: RefCell<Option<Active>>,
    known: RefCell<Option<Known>>,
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

        let this = self.this.clone();
        let serial = active.serial;
        let request = self.servers.probe(
            shell,
            document,
            symbols::METHOD,
            symbols::params,
            move |result, cx| {
                if let Some(this) = this.upgrade() {
                    this.take_answer(serial, result, cx.shell);
                }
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

impl Outline {
    /// Takes the answer to the question `serial`, unless the text or the server is
    /// another one by now.
    fn take_answer(&self, serial: u64, result: Result<Value, RequestError>, shell: &Shell) {
        let mut slot = self.active.borrow_mut();
        let Some(active) = slot.as_mut().filter(|active| active.serial == serial) else {
            return;
        };
        let now = Source::active(&self.servers, shell, symbols::METHOD, PURPOSE);
        let Ok((source, session)) = now else { return };
        if !shell.is_view_shown(VIEW) || source != active.source {
            return;
        }
        active.phase = match result {
            Ok(value) => match symbols::decode(value, &source.path) {
                Ok(mut symbols) => {
                    symbols.retain(|symbol| symbol.path == source.path);
                    self.learn(&source, &session, symbols);
                    Phase::Done
                }
                Err(_) => Phase::Unavailable("The server sent invalid document symbols".into()),
            },
            // A server that just started may answer the next time.
            Err(RequestError::Outdated | RequestError::Loading(_) | RequestError::TimedOut(_)) => {
                Phase::Debounce(Instant::now() + REFRESH_DELAY)
            }
            Err(error) => Phase::Unavailable(error.to_string()),
        };
    }

    /// Shows `symbols` from now on, which are those of the text of `session`.
    fn learn(&self, source: &Source, session: &DocumentSession, symbols: Vec<Symbol>) {
        let (text, encoding) = (session.text(), self.servers.encoding(source.document));
        let places = |range: fn(&Symbol) -> lsp_types::Range| {
            let point = |position| text::point(Some(&text), position, encoding);
            let places = (symbols.iter().map(range))
                .map(|range| point(range.start)..point(range.end))
                .collect();
            session.follow_places(places)
        };
        let ranges = places(|symbol| symbol.range);
        let names = places(|symbol| symbol.selection);
        let mut known = self.known.borrow_mut();
        let before = (known.as_ref()).filter(|known| known.is_of(source.document, &source.path));
        let rows = self.rows(before, &symbols);
        *known = Some(Known {
            document: source.document,
            path: source.path.clone(),
            symbols,
            rows,
            ranges,
            names,
        });
    }

    /// The rows for `symbols`: those from `before` for the symbols that stayed, also
    /// under another name, and new ones for the others.
    fn rows(&self, before: Option<&Known>, symbols: &[Symbol]) -> Vec<u64> {
        let mut rows = vec![None; symbols.len()];
        if let Some(before) = before {
            let names = |symbols: &[Symbol]| -> Vec<String> {
                symbols.iter().map(|symbol| symbol.name.clone()).collect()
            };
            let (old, new) = (names(&before.symbols), names(symbols));
            for step in capture_diff_slices(Algorithm::Myers, &old, &new) {
                for (old, new) in step.old_range().zip(step.new_range()) {
                    rows[new] = Some(before.rows[old]);
                }
            }
        }
        let new_row = || {
            let row = self.next_row.get();
            self.next_row.set(row + 1);
            row
        };
        (rows.into_iter())
            .map(|row| row.unwrap_or_else(new_row))
            .collect()
    }

    /// What is known about the source in front, which may be about an older text. A
    /// server that starts or loads will tell more; without one there is nothing.
    fn known(&self, shell: &Shell) -> Option<(Ref<'_, Known>, DocumentSession)> {
        let (document, session) = active_session(shell).ok()?;
        match self.servers.analysis_epoch(document, symbols::METHOD) {
            Ok(_) | Err(RequestError::Loading(_)) => {}
            Err(_) => return None,
        }
        let known = Ref::filter_map(self.known.borrow(), |known| {
            (known.as_ref()).filter(|known| known.is_of(document, &session.path()))
        });
        Some((known.ok()?, session))
    }

    /// Why nothing is shown.
    fn hint(&self, shell: &Shell) -> String {
        let source = match Source::active(&self.servers, shell, symbols::METHOD, PURPOSE) {
            Ok((source, _)) => source,
            Err(reason) => return reason,
        };
        match self.active.borrow().as_ref() {
            Some(Active {
                source: asked,
                phase: Phase::Unavailable(reason),
                ..
            }) if *asked == source => reason.clone(),
            _ => LOADING.into(),
        }
    }
}

impl Known {
    fn is_of(&self, document: DocumentId, path: &Path) -> bool {
        self.document == document && self.path == path
    }

    /// Builds the tree. Symbol branches stay open so their rows can navigate
    /// to the parent item as well as to its children.
    fn nodes(&self, depth: usize, index: &mut usize, order: Order) -> Vec<TreeNode> {
        let mut nodes = Vec::new();
        while let Some(symbol) = (self.symbols.get(*index)).filter(|symbol| symbol.depth == depth) {
            let id = self.rows[*index].to_string();
            *index += 1;
            let kind = name_kind(symbol.kind);
            let node = TreeNode {
                children: self.nodes(depth + 1, index, order),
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

    /// The deepest symbol around the caret. The place where a symbol ends is not in it.
    fn containing(&self, caret: TextPoint) -> Option<usize> {
        let ranges = self.ranges.now();
        (self.symbols.iter().zip(ranges.iter()).enumerate())
            .filter(|(_, (_, range))| range.contains(&caret))
            .max_by_key(|(_, (symbol, range))| (symbol.depth, range.start, Reverse(range.end)))
            .map(|(index, _)| index)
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

fn tree(empty_hint: impl Into<String>) -> ViewContent {
    ViewContent::Tree(TreeModel {
        empty_hint: empty_hint.into(),
        ..TreeModel::default()
    })
}

impl ViewProvider for Outline {
    fn content(&self, shell: &Shell) -> ViewContent {
        let Some((known, session)) = self.known(shell) else {
            return tree(self.hint(shell));
        };
        ViewContent::Tree(TreeModel {
            roots: known.nodes(0, &mut 0, self.order.get()),
            selected: (known.containing(session.cursor()))
                .map(|index| known.rows[index].to_string()),
            follows: Some(Followed::MovedCaret(session.cursor_moves())),
            empty_hint: "No document symbols".into(),
            ..TreeModel::default()
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (ViewEvent::TreeSelect(id) | ViewEvent::TreeActivate(id)) = event else {
            return Ok(());
        };
        let Some((known, _)) = self.known(cx.shell) else {
            return Ok(());
        };
        let index = known.rows.iter().position(|row| row.to_string() == id);
        if let Some(index) = index {
            let point = known.names.now()[index].start;
            cx.shell
                .trace_mut()
                .record("outline.revealed", &known.symbols[index].name);
            retrowork_editor::open_source(cx.shell, &known.path, point);
        }
        Ok(())
    }
}
