//! Inspection data whose adapter references are valid for one suspension.

use std::path::Path;

use retrowork_platform::{
    Followed, RowKind, RowMark, TextPoint, Tone, TreeModel, TreeNode,
    dap::types::{Scope, ScopePresentationhint, StackFrame, Thread, Variable},
};

const MAX_VALUES: usize = 2048;
pub(super) const MAX_CHILDREN: usize = 128;
const MAX_DEPTH: usize = 12;

/// The state of a frame that has no source to show.
const NO_SOURCE: RowMark = RowMark {
    meaning: "No source",
    sign: "",
    tone: Tone::Muted,
};

/// Loaded data for the current stop and frame selection.
#[derive(Default)]
pub(super) struct Inspection {
    pub threads: Vec<Thread>,
    pub frames: Vec<StackFrame>,
    pub frame: Option<i64>,
    /// The row of the call stack that the user chose last at this stop.
    pub row: Option<String>,
    /// What to say about the stack, or about the current frame.
    pub stack_message: String,
    pub stack_limited: bool,
    pub values: Values,
}

/// What a row of the call stack stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StackRow {
    /// The thread with this id.
    Thread(i64),
    /// The frame with this id.
    Frame(i64),
}

impl StackRow {
    /// The row with the id `key`, unless it only explains something.
    pub fn read(key: &str) -> Option<Self> {
        let (kind, id) = key.split_once('-')?;
        let id = id.parse().ok()?;
        match kind {
            "thread" => Some(Self::Thread(id)),
            "frame" => Some(Self::Frame(id)),
            _ => None,
        }
    }

    fn key(self) -> String {
        match self {
            Self::Thread(id) => format!("thread-{id}"),
            Self::Frame(id) => format!("frame-{id}"),
        }
    }
}

impl Inspection {
    /// The threads, with the stack of `thread` below it.
    pub fn stack(&self, thread: Option<i64>) -> TreeModel {
        let mut roots: Vec<_> = (self.threads.iter())
            .map(|item| {
                TreeNode::leaf(StackRow::Thread(item.id).key(), bounded(&item.name))
                    .with_detail(format!("Thread {}", item.id))
            })
            .collect();
        let current = thread.map(|id| StackRow::Thread(id).key());
        if let (Some(id), Some(key)) = (thread, &current) {
            let at = roots.iter().position(|row| row.id == *key);
            // The stack may be here before the names of the threads are.
            let at = at.unwrap_or_else(|| {
                roots.push(TreeNode::leaf(key, format!("Thread {id}")));
                roots.len() - 1
            });
            roots[at].children = self.frame_rows();
            roots[at].expanded = true;
        }
        let frame = (self.frames.iter()).find(|frame| Some(frame.id) == self.frame);
        let line = frame.and_then(|frame| usize::try_from(frame.line).ok());
        let frame = frame.map(|frame| StackRow::Frame(frame.id).key());
        TreeModel {
            roots,
            selected: self.row.clone().or(frame).or(current),
            follows: Some(Followed::Caret(TextPoint::new(line.unwrap_or(1).max(1), 1))),
            empty_hint: self.stack_message.clone(),
            ..TreeModel::default()
        }
    }

    /// The frames of the current thread, with an explanation below the frame it
    /// is about.
    fn frame_rows(&self) -> Vec<TreeNode> {
        let message = |text: &str| TreeNode::leaf("message", text).of_kind(RowKind::Message);
        let mut rows: Vec<_> = (self.frames.iter())
            .map(|frame| {
                let mut row = TreeNode::leaf(StackRow::Frame(frame.id).key(), bounded(&frame.name));
                if let Some((path, name)) = source(frame) {
                    row.title = Some(format!("{} {path}:{}", row.label, frame.line));
                    row.detail = Some(format!("{name}:{}", frame.line));
                } else {
                    row.mark = Some(NO_SOURCE);
                }
                if Some(frame.id) == self.frame && !self.stack_message.is_empty() {
                    row.children.push(message(&self.stack_message));
                    row.expanded = true;
                }
                row
            })
            .collect();
        if rows.is_empty() {
            rows.push(message(&self.stack_message));
        } else if self.stack_limited {
            rows.push(TreeNode::leaf("omitted", "More frames omitted"));
        }
        rows
    }
}

/// The path and the name of the file that `frame` is in, if it can be shown.
fn source(frame: &StackFrame) -> Option<(&str, &str)> {
    let path = (frame.source.as_ref())
        .and_then(|source| source.path.as_deref())
        .filter(|path| !path.is_empty() && frame.line > 0)?;
    let name = Path::new(path).file_name().and_then(|name| name.to_str());
    Some((path, name.unwrap_or(path)))
}

/// A frame's scopes and lazily fetched children. Row keys distinguish different
/// appearances of the same adapter reference.
#[derive(Default)]
pub(super) struct Values {
    roots: Vec<usize>,
    entries: Vec<Value>,
    pub message: String,
}

struct Value {
    label: String,
    reference: i64,
    depth: usize,
    expanded: bool,
    children: Option<Vec<usize>>,
    note: Option<String>,
}

impl Values {
    /// Adds the frame's scope rows and returns the keys of inexpensive scopes
    /// whose children can be requested immediately.
    pub fn scopes(&mut self, scopes: Vec<Scope>) -> Vec<usize> {
        let mut eager = Vec::new();
        for scope in scopes
            .into_iter()
            .filter(|scope| {
                !matches!(
                    scope.presentation_hint,
                    Some(ScopePresentationhint::Registers)
                )
            })
            .take(32)
        {
            let id = self.insert(bounded(&scope.name), scope.variables_reference, 0);
            self.roots.push(id);
            if !scope.expensive && scope.variables_reference > 0 {
                eager.push(id);
            }
        }
        self.message = "No arguments or locals reported".into();
        eager
    }

    /// Toggles an expandable row and returns its adapter reference if opening
    /// it requires a request for children.
    pub fn toggle(&mut self, key: usize) -> Option<i64> {
        let value = self.entries.get_mut(key)?;
        if value.reference <= 0 {
            return None;
        }
        value.expanded = !value.expanded;
        if value.expanded && value.children.is_none() {
            value.note = None;
            Some(value.reference)
        } else {
            None
        }
    }

    /// Stores returned children within the row and frame limits, marking
    /// truncation on the parent.
    pub fn loaded(&mut self, key: usize, variables: Vec<Variable>) {
        let Some(parent) = self.entries.get(key) else {
            return;
        };
        let depth = parent.depth + 1;
        let limit = MAX_CHILDREN.min(MAX_VALUES.saturating_sub(self.entries.len()));
        let omitted = variables.len() > limit;
        let children = variables
            .into_iter()
            .take(limit)
            .map(|var| {
                let value = value_summary(
                    &var.value,
                    var.variables_reference,
                    var.type_field.as_deref(),
                );
                let label = format!("{} = {value}", bounded(&var.name));
                self.insert(label, var.variables_reference, depth)
            })
            .collect::<Vec<_>>();
        if let Some(parent) = self.entries.get_mut(key) {
            parent.note = if omitted {
                Some("More values omitted".into())
            } else if children.is_empty() {
                Some("No children reported".into())
            } else {
                None
            };
            parent.children = Some(children);
        }
    }

    /// Shows an adapter error under the affected row so reopening can retry.
    pub fn failed(&mut self, key: usize, error: String) {
        if let Some(value) = self.entries.get_mut(key) {
            value.note = Some(format!("Unavailable: {}", bounded(&error)));
        }
    }

    fn insert(&mut self, label: String, reference: i64, depth: usize) -> usize {
        let id = self.entries.len();
        let limited = depth == MAX_DEPTH && reference > 0;
        self.entries.push(Value {
            label: if limited {
                format!("{label} (depth limit)")
            } else {
                label
            },
            reference: if limited { 0 } else { reference },
            depth,
            expanded: false,
            children: None,
            note: None,
        });
        id
    }

    fn node(&self, key: usize) -> TreeNode {
        let value = &self.entries[key];
        let mut node = TreeNode::leaf(key.to_string(), value.label.clone());
        node.is_folder = value.reference > 0;
        node.expanded = value.expanded;
        if value.expanded {
            node.children
                .extend(value.children.iter().flatten().map(|&key| self.node(key)));
            if let Some(note) = &value.note {
                node.children
                    .push(TreeNode::leaf(format!("note-{key}"), note.clone()));
            } else if value.children.is_none() {
                node.children
                    .push(TreeNode::leaf(format!("loading-{key}"), "Loading…"));
            }
        }
        node
    }

    /// Builds the visible scope and variable tree without requesting data.
    pub fn tree(&self) -> TreeModel {
        TreeModel {
            roots: self.roots.iter().map(|&key| self.node(key)).collect(),
            empty_hint: self.message.clone(),
            ..TreeModel::default()
        }
    }
}

/// Limit retained adapter text without interpreting its formatting.
pub(super) fn bounded(text: &str) -> String {
    let end = text.floor_char_boundary(2048);
    if end == text.len() {
        text.into()
    } else {
        format!("{}…", &text[..end])
    }
}

/// Displays the adapter's value or its type when only children were supplied.
pub(super) fn value_summary(text: &str, reference: i64, kind: Option<&str>) -> String {
    if !text.is_empty() {
        bounded(text)
    } else if reference > 0 {
        bounded(
            kind.filter(|kind| !kind.is_empty())
                .unwrap_or("<structured value>"),
        )
    } else {
        "<unavailable>".into()
    }
}
